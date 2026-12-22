//! Platform token helpers: automatic CLI retrieval (e.g. `gh auth token`),
//! expired-token detection and one-shot refresh/retry for background requests.

use std::process::{Command, Stdio};

use crate::forge::Platform;

/// CLI command that prints a token for the active account, if the platform
/// provides one.
fn cli_command(platform: Platform) -> Option<(&'static str, &'static [&'static str])> {
    match platform {
        Platform::GitHub => Some(("gh", &["auth", "token"])),
        Platform::GitLab | Platform::Gitee => None,
    }
}

/// Human-readable CLI command for settings hints and error messages.
pub(super) fn cli_hint(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::GitHub => Some("gh auth token"),
        Platform::GitLab | Platform::Gitee => None,
    }
}

pub(super) fn supports_cli(platform: Platform) -> bool {
    cli_command(platform).is_some()
}

/// Run the platform CLI token command. Returns `None` when the CLI is missing,
/// not logged in, fails, or prints an empty token.
pub(super) fn cli_token(platform: Platform) -> Option<String> {
    let (program, args) = cli_command(platform)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string();
    (!token.is_empty()).then_some(token)
}

/// True when an API or git error looks like an invalid or expired token.
pub(super) fn is_auth_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    message.contains("API 401")
        || lower.contains("http 401")
        || lower.contains("token 无效或已过期")
        || lower.contains("bad credentials")
        || lower.contains("invalid token")
        || lower.contains("invalid username or password")
        || lower.contains("invalid username or token")
        || lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("http basic: access denied")
        || (lower.contains("permission to") && lower.contains("denied"))
}

/// Effective token precedence: token refreshed/retrieved from the platform CLI
/// first, then the saved settings token, then the environment variable.
pub(super) fn resolve_effective_token(
    auto: Option<&str>,
    saved: Option<&str>,
    env: Option<&str>,
) -> Option<String> {
    auto.map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .or_else(|| super::resolve_token(saved, env))
}

/// User-facing message when an operation needs a token that is not available.
pub(super) fn token_required_message(platform: Platform, action: &str) -> String {
    let base = format!(
        "{action}需要 {} Token：请在右上角设置中填写 {} Token 或设置 {} 环境变量",
        platform.label(),
        platform.label(),
        platform.token_env()
    );
    match cli_hint(platform) {
        Some(cmd) => format!("{base}，或登录 CLI 后自动执行 {cmd} 获取。"),
        None => format!("{base}。"),
    }
}

pub(super) fn missing_token_message(platform: Platform) -> String {
    token_required_message(platform, "操作")
}

/// Run `attempt` with the initial token. When no token is configured, ask the
/// CLI first; when an attempt fails with an auth error, fetch a fresh token
/// from the CLI and retry once if it differs from the failed token.
///
/// Returns the attempt result and any token obtained from the CLI so callers
/// can cache it for subsequent requests.
pub(super) fn with_token_refresh<T, E>(
    platform: Platform,
    initial: Option<String>,
    mut fetch_cli: impl FnMut(Platform) -> Option<String>,
    mut attempt: impl FnMut(Option<&str>) -> Result<T, E>,
    error_message: impl for<'a> Fn(&'a E) -> &'a str,
) -> (Result<T, E>, Option<String>) {
    let (mut token, mut refreshed) = if initial.is_some() {
        (initial, None)
    } else {
        let cli = fetch_cli(platform);
        (cli.clone(), cli)
    };
    let first = attempt(token.as_deref());
    let Err(err) = &first else {
        return (first, refreshed);
    };
    if !is_auth_error(error_message(err)) {
        return (first, refreshed);
    }
    let Some(fresh) = fetch_cli(platform) else {
        return (first, refreshed);
    };
    if token.as_deref() == Some(fresh.as_str()) {
        return (first, refreshed);
    }
    token = Some(fresh.clone());
    refreshed = Some(fresh);
    let second = attempt(token.as_deref());
    (second, refreshed)
}
