//! Shared issue-hosting models and repository references.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Supported issue hosting platforms.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Platform {
    GitHub,
    GitLab,
    Gitee,
}

impl Platform {
    pub const ALL: [Platform; 3] = [Platform::GitHub, Platform::GitLab, Platform::Gitee];

    pub fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitee => "Gitee",
        }
    }

    pub fn host(self) -> &'static str {
        match self {
            Self::GitHub => "github.com",
            Self::GitLab => "gitlab.com",
            Self::Gitee => "gitee.com",
        }
    }

    pub fn api_env(self) -> &'static str {
        match self {
            Self::GitHub => "OOPSHELPER_GITHUB_API",
            Self::GitLab => "OOPSHELPER_GITLAB_API",
            Self::Gitee => "OOPSHELPER_GITEE_API",
        }
    }

    pub fn default_api_base(self) -> &'static str {
        match self {
            Self::GitHub => "https://api.github.com",
            Self::GitLab => "https://gitlab.com/api/v4",
            Self::Gitee => "https://gitee.com/api/v5",
        }
    }

    /// API endpoint; defaults to the public hosted API and can be overridden
    /// with the platform-specific `OOPSHELPER_*_API` env var (local mock server
    /// or self-hosted endpoint).
    pub fn api_base(self) -> String {
        std::env::var(self.api_env())
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.default_api_base().to_string())
    }


    pub fn token_env(self) -> &'static str {
        match self {
            Self::GitHub => "GITHUB_TOKEN",
            Self::GitLab => "GITLAB_TOKEN",
            Self::Gitee => "GITEE_TOKEN",
        }
    }

    pub fn token_label(self) -> &'static str {
        match self {
            Self::GitHub => "GITHUB TOKEN",
            Self::GitLab => "GITLAB TOKEN",
            Self::Gitee => "GITEE TOKEN",
        }
    }

    pub fn token_placeholder(self) -> &'static str {
        match self {
            Self::GitHub => "ghp_... 或 github_pat_...",
            Self::GitLab => "glpat-...",
            Self::Gitee => "Gitee 私人令牌",
        }
    }

    pub fn git_username(self, owner: &str) -> String {
        match self {
            Self::GitHub => "x-access-token".to_string(),
            Self::GitLab => "oauth2".to_string(),
            Self::Gitee => owner.to_string(),
        }
    }

    pub fn from_repo(repo: &str) -> Platform {
        RepoRef::parse(repo)
            .map(|repo| repo.platform)
            .unwrap_or(Platform::GitHub)
    }
}

/// A repository reference normalized from `owner/repo`, `gitlab:owner/repo`,
/// full web URLs or canonical provider keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub platform: Platform,
    /// `owner/repo` (GitHub/Gitee) or nested group path (GitLab).
    pub path: String,
}

impl RepoRef {
    pub fn parse(input: &str) -> Option<Self> {
        let raw = input.trim();
        if raw.is_empty() {
            return None;
        }

        let (platform, mut rest) = if let Some(value) = strip_explicit_prefix(raw) {
            value
        } else if let Some(value) = strip_url(raw) {
            value
        } else if let Some(value) = strip_scp_like(raw) {
            value
        } else if let Some(value) = strip_host_prefix(raw) {
            value
        } else if raw
            .split_once(':')
            .is_some_and(|(before, _)| !before.contains('/'))
        {
            // Unsupported scp-like remote (`git@example.com:owner/repo`).
            return None;
        } else {
            (Platform::GitHub, raw.to_string())
        };

        // GitLab web URLs often append `/-/issues`, `/-/tree/...`; strip that suffix.
        if platform == Platform::GitLab {
            if let Some((before, _)) = rest.split_once("/-/") {
                rest = before.to_string();
            }
        }
        rest = rest
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_matches('/')
            .to_string();
        if let Some(stripped) = rest.strip_suffix(".git") {
            rest = stripped.trim_end_matches('/').to_string();
        }

        let segments: Vec<&str> = rest.split('/').collect();
        if segments.len() < 2
            || (platform != Platform::GitLab && segments.len() != 2)
            || segments.iter().any(|segment| {
                segment.is_empty()
                    || *segment == "."
                    || *segment == ".."
                    || segment.contains(char::is_whitespace)
            })
        {
            return None;
        }
        // GitHub and Gitee are always two-level owner/repo.
        if platform == Platform::GitHub || platform == Platform::Gitee {
            if segments.len() != 2 {
                return None;
            }
        }
        if rest.contains("://") {
            return None;
        }
        let path = segments.join("/");
        Some(Self { platform, path })
    }

    pub fn key(&self) -> String {
        match self.platform {
            Platform::GitHub => self.path.clone(),
            Platform::GitLab => format!("gitlab.com/{}", self.path),
            Platform::Gitee => format!("gitee.com/{}", self.path),
        }
    }

    pub fn owner(&self) -> &str {
        self.path.split('/').next().unwrap_or("")
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or("")
    }

    pub fn web_base(&self) -> String {
        format!("https://{}/{}", self.platform.host(), self.path)
    }

    pub fn commit_url(&self, hash: &str) -> String {
        match self.platform {
            Platform::GitHub | Platform::Gitee => {
                format!("{}/commit/{hash}", self.web_base())
            }
            Platform::GitLab => format!("{}/-/commit/{hash}", self.web_base()),
        }
    }

    pub fn tag_url(&self, tag: &str) -> String {
        match self.platform {
            Platform::GitHub | Platform::Gitee => {
                format!("{}/tree/{tag}", self.web_base())
            }
            Platform::GitLab => format!("{}/-/tree/{tag}", self.web_base()),
        }
    }

    pub fn issue_url(&self, number: &IssueNumber) -> String {
        match self.platform {
            Platform::GitHub | Platform::Gitee => {
                format!("{}/issues/{}", self.web_base(), number)
            }
            Platform::GitLab => format!("{}/-/issues/{}", self.web_base(), number),
        }
    }

    pub fn git_host(&self) -> &'static str {
        self.platform.host()
    }

    pub fn git_username(&self) -> String {
        self.platform.git_username(self.owner())
    }
}

fn strip_explicit_prefix(input: &str) -> Option<(Platform, String)> {
    let lower = input.to_ascii_lowercase();
    for (prefix, platform) in [
        ("github:", Platform::GitHub),
        ("gitlab:", Platform::GitLab),
        ("gitee:", Platform::Gitee),
    ] {
        if lower.starts_with(prefix) {
            let rest = input[prefix.len()..].trim().trim_start_matches("//");
            return Some((platform, rest.to_string()));
        }
    }
    None
}

fn strip_url(input: &str) -> Option<(Platform, String)> {
    let lower = input.to_ascii_lowercase();
    let rest = ["https://", "http://", "ssh://", "git://", "git+ssh://"]
        .iter()
        .find_map(|scheme| lower.starts_with(scheme).then(|| &input[scheme.len()..]))?;
    let (authority, path) = rest.split_once('/')?;
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let platform = platform_for_host(&host)?;
    Some((platform, path.to_string()))
}

/// Parse scp-like Git remote syntax (`git@github.com:owner/repo.git`).
fn strip_scp_like(input: &str) -> Option<(Platform, String)> {
    let (authority, path) = input.split_once(':')?;
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let platform = platform_for_host(&host)?;
    Some((platform, path.to_string()))
}

fn strip_host_prefix(input: &str) -> Option<(Platform, String)> {
    let slash = input.find('/')?;
    let host = input[..slash]
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let platform = platform_for_host(&host)?;
    Some((platform, input[slash + 1..].to_string()))
}

fn platform_for_host(host: &str) -> Option<Platform> {
    match host {
        "github.com" => Some(Platform::GitHub),
        "gitlab.com" => Some(Platform::GitLab),
        "gitee.com" => Some(Platform::Gitee),
        _ => None,
    }
}

/// Issue identifier: numeric for GitHub/GitLab (`42`) and alphanumeric for
/// Gitee (`I123ABC`). Serialized as a string, deserializes legacy integers too.
/// Ordering compares numeric identifiers by value (so `2` sorts before `10`)
/// and places alphanumeric identifiers after numeric ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct IssueNumber(String);

impl IssueNumber {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Ord for IssueNumber {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.0.parse::<u64>(), other.0.parse::<u64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b).then_with(|| self.0.cmp(&other.0)),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => self.0.cmp(&other.0),
        }
    }
}

impl PartialOrd for IssueNumber {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for IssueNumber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<&str> for IssueNumber {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl From<String> for IssueNumber {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<u64> for IssueNumber {
    fn from(value: u64) -> Self {
        Self(value.to_string())
    }
}

impl From<u32> for IssueNumber {
    fn from(value: u32) -> Self {
        Self(value.to_string())
    }
}

impl From<i32> for IssueNumber {
    fn from(value: i32) -> Self {
        Self(value.to_string())
    }
}

impl From<usize> for IssueNumber {
    fn from(value: usize) -> Self {
        Self(value.to_string())
    }
}

impl FromStr for IssueNumber {
    type Err = std::convert::Infallible;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(Self::from(value))
    }
}

impl PartialEq<u64> for IssueNumber {
    fn eq(&self, other: &u64) -> bool {
        self.0 == other.to_string()
    }
}

impl PartialEq<&str> for IssueNumber {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl Serialize for IssueNumber {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for IssueNumber {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NumberVisitor;

        impl<'de> Visitor<'de> for NumberVisitor {
            type Value = IssueNumber;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an issue number string or integer")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(IssueNumber(value.to_string()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(IssueNumber(value))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(IssueNumber(value.to_string()))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(IssueNumber(value.to_string()))
            }
        }

        deserializer.deserialize_any(NumberVisitor)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Issue {
    pub id: u64,
    pub number: IssueNumber,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub user: Option<User>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub comments: u32,
    pub created_at: String,
    pub updated_at: String,
    pub html_url: String,
    /// Present when the item returned by the issues endpoint is actually a pull request.
    pub pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub login: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Label {
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug)]
pub struct FetchResult {
    pub issues: Vec<Issue>,
    pub has_more: bool,
    /// ETag of the response, for conditional polling (`If-None-Match`).
    pub etag: Option<String>,
    /// True when the server answered 304 Not Modified; `issues` is empty.
    pub not_modified: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CommentInfo {
    pub id: u64,
    pub html_url: String,
}

/// One issue reply/comment returned by the provider's list endpoint.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IssueComment {
    pub id: u64,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub html_url: String,
}
