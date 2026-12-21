//! Git operations used by the publish flow: base branch detection, tag
//! calculation, and pushing (with a token-auth fallback).

use std::path::Path;
use std::process::{Command, Stdio};

use crate::forge::RepoRef;

pub(super) fn detect_base_branch(repo_dir: &Path) -> Result<String, String> {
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

pub(super) fn resolve_tag(
    repo_dir: &Path,
    commit: &str,
    repo: &RepoRef,
    token: &str,
) -> Result<String, String> {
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
        repo,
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

pub(super) fn parse_semver(tag: &str) -> Option<(u64, u64, u64)> {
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

pub(super) fn next_tag_from_remote_tags(output: &str) -> String {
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

pub(super) fn git(repo_dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git_command(git_command(repo_dir, args), args)
}

fn git_with_token(
    repo_dir: &Path,
    args: &[&str],
    repo: &RepoRef,
    token: &str,
) -> Result<String, String> {
    let credentials = base64_encode(format!("{}:{token}", repo.git_username()).as_bytes());
    let mut command = git_command(repo_dir, args);
    // Pass the auth header through environment config so the token never shows
    // up in the process command line.
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("http.https://{}/.extraheader", repo.git_host()),
        )
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("AUTHORIZATION: basic {credentials}"),
        );
    run_git_command(command, args)
}

pub(super) fn git_net(
    repo_dir: &Path,
    args: &[&str],
    repo: &RepoRef,
    token: &str,
) -> Result<String, String> {
    match git(repo_dir, args) {
        Ok(output) => Ok(output),
        Err(first) => {
            let token = token.trim();
            if token.is_empty() {
                return Err(first);
            }
            match git_with_token(repo_dir, args, repo, token) {
                Ok(output) => Ok(output),
                Err(second) => Err(format!("{first}；使用 Token 重试仍失败：{second}")),
            }
        }
    }
}

pub(super) fn base64_encode(input: &[u8]) -> String {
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
