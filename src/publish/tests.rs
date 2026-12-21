use super::git::{base64_encode, next_tag_from_remote_tags, parse_semver};
use super::*;
use crate::forge::IssueNumber;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

struct MockApi {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

fn spawn_api(responses: Vec<(u16, &'static str)>) -> MockApi {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    std::thread::spawn(move || {
        for (status, body) in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body_bytes = vec![0u8; content_length];
            reader.read_exact(&mut body_bytes).unwrap();
            let mut full = request_line;
            full.push_str(&String::from_utf8_lossy(&body_bytes));
            captured.lock().unwrap().push(full);
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    MockApi {
        base: format!("http://{addr}"),
        requests,
    }
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "oopshelper-publish-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct TestRepo {
    root: PathBuf,
    bare: PathBuf,
    work: PathBuf,
    fix_commit: String,
    fix_commit_8: String,
}

impl Drop for TestRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn setup_repo(name: &str) -> TestRepo {
    let root = temp_dir(name);
    let bare = root.join("remote.git");
    let work = root.join("work");
    std::fs::create_dir_all(&bare).unwrap();
    git_ok(&root, &["init", "--bare", "-q", bare.to_str().unwrap()]);
    std::fs::create_dir_all(&work).unwrap();
    git_ok(&work, &["init", "-q", "-b", "main"]);
    git_ok(&work, &["config", "user.name", "Test"]);
    git_ok(&work, &["config", "user.email", "test@example.com"]);
    std::fs::write(work.join("a.txt"), "base\n").unwrap();
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-q", "-m", "initial"]);
    git_ok(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git_ok(&work, &["push", "-q", "-u", "origin", "main"]);
    git_ok(&work, &["tag", "v0.2.34"]);
    git_ok(&work, &["push", "-q", "origin", "v0.2.34"]);

    git_ok(&work, &["checkout", "-q", "-b", "oopshelper/issue-7"]);
    std::fs::write(work.join("a.txt"), "fixed\n").unwrap();
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-q", "-m", "[FIX] issue 7"]);
    let fix_commit = git_ok(&work, &["rev-parse", "HEAD"]);

    // Second issue branch off the same base, touching another file.
    git_ok(&work, &["checkout", "-q", "-b", "oopshelper/issue-8", "main"]);
    std::fs::write(work.join("b.txt"), "fix 8\n").unwrap();
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-q", "-m", "[FIX] issue 8"]);
    let fix_commit_8 = git_ok(&work, &["rev-parse", "HEAD"]);
    TestRepo {
        root,
        bare,
        work,
        fix_commit,
        fix_commit_8,
    }
}

#[test]
fn semver_parsing_and_next_tag_bump() {
    assert_eq!(parse_semver("v0.2.34"), Some((0, 2, 34)));
    assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3)));
    assert_eq!(parse_semver("0.2.34"), None);
    assert_eq!(parse_semver("v0.2"), None);
    assert_eq!(parse_semver("v0.2.3.4"), None);
    assert_eq!(parse_semver("v0.2.x"), None);

    let sample = "\
abc\trefs/tags/v0.2.9
def\trefs/tags/v0.2.34
def\trefs/tags/v0.2.34^{}
xyz\trefs/tags/not-a-tag
";
    assert_eq!(next_tag_from_remote_tags(sample), "v0.2.35");
    assert_eq!(next_tag_from_remote_tags(""), "v0.1.0");
}

#[test]
fn base64_encodes_credentials() {
    assert_eq!(
        base64_encode(b"x-access-token:tok"),
        "eC1hY2Nlc3MtdG9rZW46dG9r"
    );
    assert_eq!(base64_encode(b"a"), "YQ==");
    assert_eq!(base64_encode(b"ab"), "YWI=");
}

#[test]
fn comment_includes_commit_hash_tag_and_summary() {
    let commit = "cda6d61f13a9ea4416c97ec705d048403f2b7558";
    let comment = build_comment("o/r", 42, "main", commit, "v0.2.35", "修复了问题");
    assert!(comment.contains("`cda6d61`"), "{comment}");
    assert!(comment.contains(commit), "{comment}");
    assert!(comment.contains("`v0.2.35`"), "{comment}");
    assert!(comment.contains("`main`"), "{comment}");
    assert!(comment.contains("`oopshelper/issue-42`"), "{comment}");
    assert!(
        comment.contains(
            "（<https://github.com/o/r/commit/cda6d61f13a9ea4416c97ec705d048403f2b7558>）"
        ),
        "{comment}"
    );
    assert!(
        comment.contains("（<https://github.com/o/r/tree/v0.2.35>）"),
        "{comment}"
    );
    assert!(comment.contains("修复了问题"), "{comment}");

    let empty = build_comment("o/r", 42, "main", commit, "v0.1.0", "  ");
    assert!(empty.contains("未返回文本总结"), "{empty}");

    let gitlab = build_comment(
        "gitlab.com/group/repo",
        IssueNumber::from(42),
        "main",
        commit,
        "v0.2.35",
        "ok",
    );
    assert!(
        gitlab.contains(
            "（<https://gitlab.com/group/repo/-/commit/cda6d61f13a9ea4416c97ec705d048403f2b7558>）"
        ),
        "{gitlab}"
    );
    assert!(
        gitlab.contains("（<https://gitlab.com/group/repo/-/tree/v0.2.35>）"),
        "{gitlab}"
    );

    let gitee = build_comment(
        "gitee.com/o/r",
        IssueNumber::from("I123ABC"),
        "master",
        commit,
        "v0.2.35",
        "ok",
    );
    assert!(
        gitee.contains(
            "（<https://gitee.com/o/r/commit/cda6d61f13a9ea4416c97ec705d048403f2b7558>）"
        ),
        "{gitee}"
    );
    assert!(
        gitee.contains("（<https://gitee.com/o/r/tree/v0.2.35>）"),
        "{gitee}"
    );
    assert!(gitee.contains("oopshelper/issue-I123ABC"), "{gitee}");
}

#[test]
fn publish_merges_pushes_tag_and_comments_then_retries_idempotently() {
    let repo = setup_repo("e2e");
    let api = spawn_api(vec![
        (
            201,
            r#"{"id":77,"html_url":"https://github.com/o/r/issues/7#issuecomment-77"}"#,
        ),
        (200, r#"{"state":"closed"}"#),
    ]);
    let request = PublishBatchRequest {
        repo: "o/r",
        repo_dir: &repo.work,
        items: vec![PublishItem {
            number: IssueNumber::from(7),
            final_answer: "问题原因：x\n修改：a.txt",
            existing_comment_id: None,
        }],
        token: "tok",
        close_issues: true,
    };
    let outcome = publish_batch_with_api(&api.base, false, &request).expect("publish");
    assert_eq!(outcome.base_branch, "main");
    let item = &outcome.items[0];
    assert_eq!(item.number, 7);
    assert_eq!(item.commit_hash, repo.fix_commit);
    assert_eq!(outcome.tag, "v0.2.35");
    assert_eq!(item.comment.id, 77);
    assert!(item.closed);

    assert_eq!(
        git_ok(&repo.bare, &["rev-parse", "refs/heads/main"]),
        repo.fix_commit
    );
    assert_eq!(
        git_ok(&repo.bare, &["rev-parse", "refs/tags/v0.2.35"]),
        repo.fix_commit
    );
    assert_eq!(
        git_ok(&repo.work, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );
    assert_eq!(git_ok(&repo.work, &["status", "--porcelain"]), "");

    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].starts_with("POST /repos/o/r/issues/7/comments "),
        "{}",
        requests[0]
    );
    assert!(requests[0].contains(&repo.fix_commit[..7]));
    assert!(requests[0].contains("v0.2.35"));
    assert!(requests[0].contains("问题原因"));
    assert!(
        requests[1].starts_with("PATCH /repos/o/r/issues/7 "),
        "{}",
        requests[1]
    );

    // Retry after a partial failure: tag is reused (not bumped) and the
    // existing comment is updated in place.
    let api = spawn_api(vec![(
        200,
        r#"{"id":77,"html_url":"https://github.com/o/r/issues/7#issuecomment-77"}"#,
    )]);
    let retry = PublishBatchRequest {
        repo: "o/r",
        repo_dir: &repo.work,
        items: vec![PublishItem {
            number: IssueNumber::from(7),
            final_answer: "问题原因：x\n修改：a.txt",
            existing_comment_id: Some(77),
        }],
        token: "tok",
        close_issues: false,
    };
    let outcome = publish_batch_with_api(&api.base, false, &retry).expect("retry publish");
    assert_eq!(outcome.tag, "v0.2.35");
    assert_eq!(outcome.items[0].commit_hash, repo.fix_commit);
    assert!(!outcome.items[0].closed);
    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("PATCH /repos/o/r/issues/comments/77 "),
        "{}",
        requests[0]
    );
}

#[test]
fn batch_publish_creates_one_tag_and_comments_each_issue() {
    let repo = setup_repo("batch");
    // Per issue: create comment, then close issue.
    let api = spawn_api(vec![
        (
            201,
            r#"{"id":71,"html_url":"https://github.com/o/r/issues/7#issuecomment-71"}"#,
        ),
        (200, r#"{"state":"closed"}"#),
        (
            201,
            r#"{"id":81,"html_url":"https://github.com/o/r/issues/8#issuecomment-81"}"#,
        ),
        (200, r#"{"state":"closed"}"#),
    ]);
    let request = PublishBatchRequest {
        repo: "o/r",
        repo_dir: &repo.work,
        items: vec![
            PublishItem {
                number: IssueNumber::from(7),
                final_answer: "修复 7",
                existing_comment_id: None,
            },
            PublishItem {
                number: IssueNumber::from(8),
                final_answer: "修复 8",
                existing_comment_id: None,
            },
        ],
        token: "tok",
        close_issues: true,
    };
    let outcome = publish_batch_with_api(&api.base, false, &request).expect("batch publish");
    assert_eq!(outcome.base_branch, "main");
    // Exactly one new tag for the whole batch.
    assert_eq!(outcome.tag, "v0.2.35");
    assert_eq!(outcome.items.len(), 2);
    assert_eq!(outcome.items[0].number, 7);
    assert_eq!(outcome.items[0].commit_hash, repo.fix_commit);
    assert!(outcome.items[0].closed);
    assert_eq!(outcome.items[1].number, 8);
    assert_eq!(outcome.items[1].commit_hash, repo.fix_commit_8);
    assert!(outcome.items[1].closed);

    let final_head = git_ok(&repo.bare, &["rev-parse", "refs/heads/main"]);
    // Issue 7 fast-forwarded, issue 8 was merged with a merge commit.
    assert_ne!(final_head, repo.fix_commit_8);
    assert_eq!(
        git_ok(&repo.bare, &["rev-parse", "refs/tags/v0.2.35"]),
        final_head
    );
    let tags = git_ok(&repo.bare, &["tag", "--list"]);
    assert_eq!(tags.lines().count(), 2, "{tags}");
    assert!(tags.contains("v0.2.34"), "{tags}");
    assert!(!tags.contains("v0.2.36"), "{tags}");
    // Both fixes are reachable from the remote base branch.
    git_ok(
        &repo.bare,
        &["merge-base", "--is-ancestor", &repo.fix_commit, &final_head],
    );
    git_ok(
        &repo.bare,
        &["merge-base", "--is-ancestor", &repo.fix_commit_8, &final_head],
    );
    assert_eq!(git_ok(&repo.work, &["status", "--porcelain"]), "");

    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(
        requests[0].starts_with("POST /repos/o/r/issues/7/comments "),
        "{}",
        requests[0]
    );
    assert!(requests[0].contains(&repo.fix_commit[..7]));
    assert!(requests[0].contains("v0.2.35"));
    assert!(requests[0].contains("修复 7"));
    assert!(
        requests[1].starts_with("PATCH /repos/o/r/issues/7 "),
        "{}",
        requests[1]
    );
    assert!(
        requests[2].starts_with("POST /repos/o/r/issues/8/comments "),
        "{}",
        requests[2]
    );
    assert!(requests[2].contains(&repo.fix_commit_8[..7]));
    assert!(requests[2].contains("v0.2.35"));
    assert!(requests[2].contains("修复 8"));
    assert!(
        requests[3].starts_with("PATCH /repos/o/r/issues/8 "),
        "{}",
        requests[3]
    );
}

#[test]
fn batch_publish_reports_partial_progress_when_second_comment_fails() {
    let repo = setup_repo("batch-partial");
    let api = spawn_api(vec![
        (
            201,
            r#"{"id":71,"html_url":"https://github.com/o/r/issues/7#issuecomment-71"}"#,
        ),
        (
            403,
            r#"{"message":"Resource not accessible by integration"}"#,
        ),
    ]);
    let request = PublishBatchRequest {
        repo: "o/r",
        repo_dir: &repo.work,
        items: vec![
            PublishItem {
                number: IssueNumber::from(7),
                final_answer: "修复 7",
                existing_comment_id: None,
            },
            PublishItem {
                number: IssueNumber::from(8),
                final_answer: "修复 8",
                existing_comment_id: None,
            },
        ],
        token: "tok",
        close_issues: false,
    };
    let err = publish_batch_with_api(&api.base, false, &request).expect_err("second comment fails");
    assert!(err.message.contains("回复 issue 失败"), "{}", err.message);
    assert!(err.message.contains("#8"), "{}", err.message);
    assert_eq!(err.progress.tag.as_deref(), Some("v0.2.35"));
    assert_eq!(err.progress.items.len(), 2);
    assert_eq!(err.progress.items[0].commit_hash.as_deref(), Some(repo.fix_commit.as_str()));
    assert_eq!(err.progress.items[0].comment.as_ref().map(|c| c.id), Some(71));
    assert_eq!(
        err.progress.items[1].commit_hash.as_deref(),
        Some(repo.fix_commit_8.as_str())
    );
    assert!(err.progress.items[1].comment.is_none());
    // The tag was already pushed, so a retry reuses it instead of bumping.
    assert_eq!(
        git_ok(&repo.bare, &["rev-parse", "refs/tags/v0.2.35"]),
        git_ok(&repo.bare, &["rev-parse", "refs/heads/main"])
    );
    assert_eq!(git_ok(&repo.bare, &["tag", "--list"]).lines().count(), 2);
}

#[test]
fn publish_comments_and_closes_on_gitlab() {
    let repo = setup_repo("gitlab");
    let api = spawn_api(vec![
        (201, r#"{"id":77}"#),
        (200, r#"{"state":"closed"}"#),
    ]);
    let request = PublishBatchRequest {
        repo: "gitlab.com/o/r",
        repo_dir: &repo.work,
        items: vec![PublishItem {
            number: IssueNumber::from(7),
            final_answer: "修复 7",
            existing_comment_id: None,
        }],
        token: "tok",
        close_issues: true,
    };
    let outcome = publish_batch_with_api(&api.base, false, &request).expect("gitlab publish");
    assert_eq!(outcome.items.len(), 1);
    assert!(outcome.items[0].closed);
    assert_eq!(
        outcome.items[0].comment.html_url,
        "https://gitlab.com/o/r/-/issues/7#note_77"
    );
    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].starts_with("POST /projects/o%2Fr/issues/7/notes "),
        "{}",
        requests[0]
    );
    assert!(requests[0].contains("修复 7"), "{}", requests[0]);
    assert!(
        requests[0].contains("https://gitlab.com/o/r/-/commit/"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("PUT /projects/o%2Fr/issues/7 "),
        "{}",
        requests[1]
    );
    assert!(requests[1].contains("\"state_event\""), "{}", requests[1]);
}

#[test]
fn publish_comments_on_gitee_with_alphanumeric_issue_number() {
    let repo = setup_repo("gitee");
    git_ok(
        &repo.work,
        &["branch", "oopshelper/issue-I123ABC", &repo.fix_commit],
    );
    let api = spawn_api(vec![(201, r#"{"id":88}"#)]);
    let request = PublishBatchRequest {
        repo: "gitee.com/o/r",
        repo_dir: &repo.work,
        items: vec![PublishItem {
            number: IssueNumber::from("I123ABC"),
            final_answer: "修复 Gitee issue",
            existing_comment_id: None,
        }],
        token: "tok",
        close_issues: false,
    };
    let outcome = publish_batch_with_api(&api.base, false, &request).expect("gitee publish");
    assert_eq!(outcome.items.len(), 1);
    assert_eq!(
        outcome.items[0].comment.html_url,
        "https://gitee.com/o/r/issues/I123ABC#note-88"
    );
    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0].starts_with("POST /repos/o/r/issues/I123ABC/comments?access_token=tok "),
        "{}",
        requests[0]
    );
    assert!(
        requests[0].contains(&format!("https://gitee.com/o/r/commit/{}", repo.fix_commit)),
        "{}",
        requests[0]
    );
    assert!(
        requests[0].contains("oopshelper/issue-I123ABC"),
        "{}",
        requests[0]
    );
}

#[test]
fn publish_rejects_dirty_working_tree_without_touching_remote() {
    let repo = setup_repo("dirty");
    std::fs::write(repo.work.join("a.txt"), "uncommitted\n").unwrap();
    let api = spawn_api(vec![]);
    let request = PublishBatchRequest {
        repo: "o/r",
        repo_dir: &repo.work,
        items: vec![PublishItem {
            number: IssueNumber::from(7),
            final_answer: "",
            existing_comment_id: None,
        }],
        token: "tok",
        close_issues: false,
    };
    let err = publish_batch_with_api(&api.base, false, &request).expect_err("dirty must fail");
    assert!(err.message.contains("未提交的修改"), "{}", err.message);
    assert!(err.progress.tag.is_none());
    assert!(err.progress.items[0].commit_hash.is_none());
    assert_eq!(
        git_ok(&repo.bare, &["rev-parse", "refs/heads/main"]),
        git_ok(&repo.work, &["rev-parse", "refs/remotes/origin/main"])
    );
    assert!(git_ok(&repo.bare, &["tag", "--list", "v0.2.35"]).is_empty());
    assert!(api.requests.lock().unwrap().is_empty());
}

#[test]
fn publish_reports_partial_progress_when_comment_fails() {
    let repo = setup_repo("partial");
    let api = spawn_api(vec![(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    )]);
    let request = PublishBatchRequest {
        repo: "o/r",
        repo_dir: &repo.work,
        items: vec![PublishItem {
            number: IssueNumber::from(7),
            final_answer: "summary",
            existing_comment_id: None,
        }],
        token: "tok",
        close_issues: false,
    };
    let err = publish_batch_with_api(&api.base, false, &request).expect_err("comment must fail");
    assert!(err.message.contains("回复 issue 失败"), "{}", err.message);
    assert_eq!(
        err.progress.items[0].commit_hash.as_deref(),
        Some(repo.fix_commit.as_str())
    );
    assert_eq!(err.progress.tag.as_deref(), Some("v0.2.35"));
    assert!(err.progress.items[0].comment.is_none());
    // The tag was already pushed, so the remote has it for the retry.
    assert_eq!(
        git_ok(&repo.bare, &["rev-parse", "refs/tags/v0.2.35"]),
        repo.fix_commit
    );
}
