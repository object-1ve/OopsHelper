//! Publish a completed omp fix: merge the issue branch into the base branch,
//! push it with a new `v*` tag (which triggers the repo's release/packaging
//! Action), then reply to the GitHub issue and optionally close it.

use std::path::Path;
use std::process::{Command, Stdio};

use crate::github::{self, CommentInfo};

pub struct PublishRequest<'a> {
    pub repo: &'a str,
    pub number: u64,
    pub repo_dir: &'a Path,
    pub final_answer: &'a str,
    pub token: &'a str,
    pub existing_comment_id: Option<u64>,
    pub close_issue: bool,
}

/// Progress made before a failure, so the UI can persist partial results
/// (merged commit / pushed tag / posted comment) and retry safely.
#[derive(Debug, Clone, Default)]
pub struct PublishProgress {
    pub base_branch: Option<String>,
    pub commit_hash: Option<String>,
    pub tag: Option<String>,
    pub comment: Option<CommentInfo>,
    pub closed: bool,
}

#[derive(Debug)]
pub struct PublishOutcome {
    pub base_branch: String,
    pub commit_hash: String,
    pub tag: String,
    pub comment: CommentInfo,
    pub closed: bool,
}

#[derive(Debug)]
pub struct PublishError {
    pub progress: PublishProgress,
    pub message: String,
}

pub fn publish(req: &PublishRequest<'_>) -> Result<PublishOutcome, PublishError> {
    publish_with_api(&github::api_base(), true, req)
}

fn publish_with_api(
    api_base: &str,
    use_proxy: bool,
    req: &PublishRequest<'_>,
) -> Result<PublishOutcome, PublishError> {
    let mut progress = PublishProgress::default();
    let fail = |progress: PublishProgress, message: String| PublishError { progress, message };

    let repo_dir = req.repo_dir;
    if !repo_dir.is_dir() || !repo_dir.join(".git").exists() {
        return Err(fail(
            progress,
            format!("本地仓库路径无效：{}", repo_dir.display()),
        ));
    }
    let dirty = match git(repo_dir, &["status", "--porcelain"]) {
        Ok(out) => out,
        Err(err) => return Err(fail(progress, err)),
    };
    if !dirty.trim().is_empty() {
        return Err(fail(
            progress,
            "本地仓库有未提交的修改，请先提交或还原后再发布。".to_string(),
        ));
    }

    let fix_branch = format!("oopshelper/issue-{}", req.number);
    if let Err(err) = git(
        repo_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{fix_branch}"),
        ],
    ) {
        return Err(fail(
            progress,
            format!("未找到本地修复分支 {fix_branch}：{err}"),
        ));
    }

    let base_branch = match detect_base_branch(repo_dir) {
        Ok(branch) => branch,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.base_branch = Some(base_branch.clone());

    if let Err(message) = git_net(repo_dir, &["fetch", "origin", "--tags"], req.token) {
        return Err(fail(progress, format!("同步远端失败：{message}")));
    }

    if let Err(message) = git(repo_dir, &["checkout", &base_branch]) {
        return Err(fail(
            progress,
            format!("切换到 {base_branch} 失败：{message}"),
        ));
    }

    let origin_base = format!("origin/{base_branch}");
    if git(
        repo_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{origin_base}"),
        ],
    )
    .is_ok()
    {
        if let Err(message) = git(repo_dir, &["merge", "--ff-only", &origin_base]) {
            return Err(fail(
                progress,
                format!("本地 {base_branch} 无法快进到 {origin_base}（可能已分叉）：{message}"),
            ));
        }
    }

    if git(repo_dir, &["merge", "--ff-only", &fix_branch]).is_err() {
        if let Err(message) = git(repo_dir, &["merge", "--no-edit", &fix_branch]) {
            let _ = git(repo_dir, &["merge", "--abort"]);
            return Err(fail(
                progress,
                format!("合并 {fix_branch} 到 {base_branch} 失败：{message}"),
            ));
        }
    }

    let commit_hash = match git(repo_dir, &["rev-parse", "HEAD"]) {
        Ok(hash) => hash,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.commit_hash = Some(commit_hash.clone());

    let tag = match resolve_tag(repo_dir, &commit_hash, req.token) {
        Ok(tag) => tag,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.tag = Some(tag.clone());

    if let Err(message) = git_net(
        repo_dir,
        &["push", "origin", &format!("refs/heads/{base_branch}")],
        req.token,
    ) {
        return Err(fail(
            progress,
            format!("推送 {base_branch} 失败：{message}"),
        ));
    }
    if let Err(message) = git_net(
        repo_dir,
        &["push", "origin", &format!("refs/tags/{tag}")],
        req.token,
    ) {
        return Err(fail(progress, format!("推送标签 {tag} 失败：{message}")));
    }

    let comment_body = build_comment(
        req.repo,
        req.number,
        &base_branch,
        &commit_hash,
        &tag,
        req.final_answer,
    );
    let comment = match github::upsert_issue_comment_at(
        api_base,
        use_proxy,
        req.repo,
        req.number,
        &comment_body,
        req.existing_comment_id,
        req.token,
    ) {
        Ok(comment) => comment,
        Err(message) => return Err(fail(progress, format!("回复 issue 失败：{message}"))),
    };
    progress.comment = Some(comment.clone());

    let mut closed = false;
    if req.close_issue {
        if let Err(message) =
            github::close_issue_at(api_base, use_proxy, req.repo, req.number, req.token)
        {
            return Err(fail(progress, format!("关闭 issue 失败：{message}")));
        }
        progress.closed = true;
        closed = true;
    }

    Ok(PublishOutcome {
        base_branch,
        commit_hash,
        tag,
        comment,
        closed,
    })
}

fn detect_base_branch(repo_dir: &Path) -> Result<String, String> {
    if let Ok(reference) = git(repo_dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
    {
        if let Some(branch) = reference.trim().strip_prefix("origin/") {
            if !branch.is_empty() {
                return Ok(branch.to_string());
            }
        }
    }
    for candidate in ["main", "master"] {
        if git(
            repo_dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{candidate}"),
            ],
        )
        .is_ok()
        {
            return Ok(candidate.to_string());
        }
    }
    Err("无法确定主分支（未找到 origin/HEAD、main 或 master）".to_string())
}

fn resolve_tag(repo_dir: &Path, commit: &str, token: &str) -> Result<String, String> {
    // Reuse a `v*` tag already pointing at the merged commit (idempotent retry).
    let existing = git(repo_dir, &["tag", "--points-at", commit, "--list", "v*"])?;
    if let Some(tag) = existing
        .lines()
        .map(str::trim)
        .filter(|line| parse_semver(line).is_some())
        .max_by_key(|line| parse_semver(line))
    {
        return Ok(tag.to_string());
    }

    let remote_tags = git_net(
        repo_dir,
        &["ls-remote", "--tags", "origin", "refs/tags/v*"],
        token,
    )?;
    let next = next_tag_from_remote_tags(&remote_tags);
    if git(
        repo_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/tags/{next}"),
        ],
    )
    .is_ok()
    {
        return Err(format!(
            "本地已存在标签 {next}，但未指向当前提交，请先删除或检查仓库状态后重试"
        ));
    }
    git(repo_dir, &["tag", &next, commit]).map_err(|err| format!("创建标签 {next} 失败：{err}"))?;
    Ok(next)
}

fn parse_semver(tag: &str) -> Option<(u64, u64, u64)> {
    let rest = tag.strip_prefix('v')?;
    let mut parts = rest.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn next_tag_from_remote_tags(output: &str) -> String {
    let latest = output
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter_map(|reference| reference.strip_prefix("refs/tags/"))
        .filter(|name| !name.ends_with("^{}"))
        .filter_map(parse_semver)
        .max();
    match latest {
        Some((major, minor, patch)) => format!("v{major}.{minor}.{}", patch + 1),
        None => "v0.1.0".to_string(),
    }
}

pub fn build_comment(
    repo: &str,
    number: u64,
    base_branch: &str,
    commit_hash: &str,
    tag: &str,
    final_answer: &str,
) -> String {
    let short = &commit_hash[..commit_hash.len().min(7)];
    let summary = final_answer.trim();
    let summary = if summary.is_empty() {
        "omp 已完成修复，但未返回文本总结，请查看对应提交的改动。"
    } else {
        summary
    };
    format!(
        "已通过 OopsHelper + omp 完成修复并合并到 `{base_branch}`。\n\n\
- 提交：`{short}`（https://github.com/{repo}/commit/{commit_hash}）\n\
- 标签：`{tag}`（https://github.com/{repo}/tree/{tag}）\n\
- 分支：`oopshelper/issue-{number}`\n\n\
### 修复总结\n\n{summary}\n"
    )
}

fn git_command(repo_dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn run_git_command(mut command: Command, args: &[&str]) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|err| format!("无法执行 git：{err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(format!("git {} 失败：{detail}", args.join(" ")))
    }
}

fn git(repo_dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git_command(git_command(repo_dir, args), args)
}

fn git_with_token(repo_dir: &Path, args: &[&str], token: &str) -> Result<String, String> {
    let credentials = base64_encode(format!("x-access-token:{token}").as_bytes());
    let mut command = git_command(repo_dir, args);
    // Pass the auth header through environment config so the token never shows
    // up in the process command line.
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader")
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("AUTHORIZATION: basic {credentials}"),
        );
    run_git_command(command, args)
}

fn git_net(repo_dir: &Path, args: &[&str], token: &str) -> Result<String, String> {
    match git(repo_dir, args) {
        Ok(output) => Ok(output),
        Err(first) => {
            let token = token.trim();
            if token.is_empty() {
                return Err(first);
            }
            match git_with_token(repo_dir, args, token) {
                Ok(output) => Ok(output),
                Err(second) => Err(format!("{first}；使用 Token 重试仍失败：{second}")),
            }
        }
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        output.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        output.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            output.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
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
        TestRepo {
            root,
            bare,
            work,
            fix_commit,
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
        assert_eq!(base64_encode(b"x-access-token:tok"), "eC1hY2Nlc3MtdG9rZW46dG9r");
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
        assert!(comment.contains("修复了问题"), "{comment}");

        let empty = build_comment("o/r", 42, "main", commit, "v0.1.0", "  ");
        assert!(empty.contains("未返回文本总结"), "{empty}");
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
        let request = PublishRequest {
            repo: "o/r",
            number: 7,
            repo_dir: &repo.work,
            final_answer: "问题原因：x\n修改：a.txt",
            token: "tok",
            existing_comment_id: None,
            close_issue: true,
        };
        let outcome = publish_with_api(&api.base, false, &request).expect("publish");
        assert_eq!(outcome.base_branch, "main");
        assert_eq!(outcome.commit_hash, repo.fix_commit);
        assert_eq!(outcome.tag, "v0.2.35");
        assert_eq!(outcome.comment.id, 77);
        assert!(outcome.closed);

        assert_eq!(
            git_ok(&repo.bare, &["rev-parse", "refs/heads/main"]),
            repo.fix_commit
        );
        assert_eq!(
            git_ok(&repo.bare, &["rev-parse", "refs/tags/v0.2.35"]),
            repo.fix_commit
        );
        assert_eq!(git_ok(&repo.work, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
        assert_eq!(git_ok(&repo.work, &["status", "--porcelain"]), "");

        let requests = api.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0].starts_with("POST /repos/o/r/issues/7/comments "),
            "{}",
            requests[0]
        );
        assert!(requests[0].contains("cda") || requests[0].contains(&repo.fix_commit[..7]));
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
        let retry = PublishRequest {
            repo: "o/r",
            number: 7,
            repo_dir: &repo.work,
            final_answer: "问题原因：x\n修改：a.txt",
            token: "tok",
            existing_comment_id: Some(77),
            close_issue: false,
        };
        let outcome = publish_with_api(&api.base, false, &retry).expect("retry publish");
        assert_eq!(outcome.tag, "v0.2.35");
        assert_eq!(outcome.commit_hash, repo.fix_commit);
        assert!(!outcome.closed);
        let requests = api.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("PATCH /repos/o/r/issues/comments/77 "),
            "{}",
            requests[0]
        );
    }

    #[test]
    fn publish_rejects_dirty_working_tree_without_touching_remote() {
        let repo = setup_repo("dirty");
        std::fs::write(repo.work.join("a.txt"), "uncommitted\n").unwrap();
        let api = spawn_api(vec![]);
        let request = PublishRequest {
            repo: "o/r",
            number: 7,
            repo_dir: &repo.work,
            final_answer: "",
            token: "tok",
            existing_comment_id: None,
            close_issue: false,
        };
        let err = publish_with_api(&api.base, false, &request).expect_err("dirty must fail");
        assert!(err.message.contains("未提交的修改"), "{}", err.message);
        assert!(err.progress.tag.is_none());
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
        let request = PublishRequest {
            repo: "o/r",
            number: 7,
            repo_dir: &repo.work,
            final_answer: "summary",
            token: "tok",
            existing_comment_id: None,
            close_issue: false,
        };
        let err = publish_with_api(&api.base, false, &request).expect_err("comment must fail");
        assert!(err.message.contains("回复 issue 失败"), "{}", err.message);
        assert_eq!(err.progress.commit_hash.as_deref(), Some(repo.fix_commit.as_str()));
        assert_eq!(err.progress.tag.as_deref(), Some("v0.2.35"));
        assert!(err.progress.comment.is_none());
        // The tag was already pushed, so the remote has it for the retry.
        assert_eq!(
            git_ok(&repo.bare, &["rev-parse", "refs/tags/v0.2.35"]),
            repo.fix_commit
        );
    }
}
