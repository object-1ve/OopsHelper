//! Self-update: check the GitHub release manifest (`latest.json`), download
//! and SHA-256 verify the new MSI installer, then install it on restart.
//!
//! Flow:
//! 1. `check_from_url` fetches `latest.json` published by the release workflow
//!    and compares its version with the running binary (`CARGO_PKG_VERSION`).
//! 2. `download_update` streams `assets["windows-x86_64"]` into
//!    `%APPDATA%\OopsHelper\update\`, verifying size + SHA-256.
//! 3. `spawn_apply` copies the current executable to
//!    `%APPDATA%\OopsHelper\update\apply-helper.exe` and starts it with
//!    `--apply-update <pid> <msi> <target>`; the old process exits, the helper
//!    waits for it, runs `msiexec /i <msi> /qn /norestart`, and restarts the
//!    installed executable.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::forge::build_agent;

/// Default updater manifest (attached to every release by the workflow).
pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/object-1ve/OopsHelper/releases/latest/download/latest.json";
/// Platform key inside the manifest's `assets` map.
pub const ASSET_KEY: &str = "windows-x86_64";
/// Command-line flag used by the MSI install helper mode.
pub const APPLY_FLAG: &str = "--apply-update";
/// Error returned when the user cancels an in-flight download.
pub const CANCELLED: &str = "已中断更新";

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct UpdateAsset {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UpdateManifest {
    pub version: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub assets: HashMap<String, UpdateAsset>,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub pub_date: Option<String>,
    pub asset: UpdateAsset,
}

/// Manifest URL; overridable with `OOPSHELPER_UPDATE_URL` (mirrors or tests).
pub fn manifest_url() -> String {
    std::env::var("OOPSHELPER_UPDATE_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string())
}

/// Parse `X.Y.Z` (optional `v` prefix; `-pre`/`+meta` suffixes are ignored).
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let rest = text.trim().trim_start_matches('v');
    let core = rest.split(['-', '+']).next().unwrap_or(rest);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when `remote` is a strictly newer version than `current`.
pub fn is_newer(remote: &str, current: &str) -> bool {
    match (parse_version(remote), parse_version(current)) {
        (Some(remote), Some(current)) => remote > current,
        _ => false,
    }
}

pub fn parse_manifest(text: &str) -> Result<UpdateManifest, String> {
    serde_json::from_str::<UpdateManifest>(text).map_err(|err| format!("解析更新清单失败：{err}"))
}

fn validate_asset(asset: &UpdateAsset) -> Result<(), String> {
    let url = asset.url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("更新清单中的下载地址无效".to_string());
    }
    let sha = asset.sha256.trim();
    if sha.len() != 64 || !sha.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("更新清单缺少有效的 SHA-256 校验值".to_string());
    }
    Ok(())
}

/// Check the manifest at `url`; returns `Ok(None)` when already up to date.
pub fn check_from_url(url: &str, current_version: &str) -> Result<Option<UpdateInfo>, String> {
    let agent = build_agent(true);
    let mut response = agent
        .get(url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsHelper")
        .call()
        .map_err(|err| format!("检查更新失败：{err}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取更新清单失败：{err}"))?;
    if status == 404 {
        return Err("检查更新失败：尚未发布任何版本".to_string());
    }
    if status != 200 {
        return Err(format!("检查更新失败：HTTP {status}"));
    }
    let manifest = parse_manifest(&text)?;
    if !is_newer(&manifest.version, current_version) {
        return Ok(None);
    }
    let asset = manifest
        .assets
        .get(ASSET_KEY)
        .cloned()
        .ok_or_else(|| "更新清单缺少 windows-x86_64 资源".to_string())?;
    validate_asset(&asset)?;
    Ok(Some(UpdateInfo {
        version: manifest.version,
        notes: manifest.notes.unwrap_or_default(),
        pub_date: manifest.pub_date,
        asset,
    }))
}

fn sanitize_version(version: &str) -> String {
    version
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Download the update executable into `dest_dir`, verifying size + SHA-256.
///
/// Blocking; run on a worker thread. `cancel` is polled between chunks; on
/// cancellation the partial file is removed and [`CANCELLED`] is returned.
/// `progress` receives the number of bytes downloaded so far.
pub fn download_update(
    info: &UpdateInfo,
    dest_dir: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(u64),
) -> Result<PathBuf, String> {
    validate_asset(&info.asset)?;
    fs::create_dir_all(dest_dir).map_err(|err| format!("创建更新目录失败：{err}"))?;
    let safe_version = sanitize_version(&info.version);
    let final_path = dest_dir.join(format!("OopsHelper-{safe_version}.msi"));
    let part_path = dest_dir.join(format!("OopsHelper-{safe_version}.msi.part"));
    let _ = fs::remove_file(&part_path);

    let agent = build_agent(true);
    let mut response = agent
        .get(info.asset.url.trim())
        .header("User-Agent", "OopsHelper")
        .call()
        .map_err(|err| format!("下载更新失败：{err}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("下载更新失败：HTTP {status}"));
    }
    let total = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .or(info.asset.size);

    let mut file = fs::File::create(&part_path).map_err(|err| format!("创建更新文件失败：{err}"))?;
    let mut reader = response.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_reported: u64 = 0;

    loop {
        if cancel.load(Ordering::SeqCst) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(CANCELLED.to_string());
        }
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err(format!("下载更新失败：{err}"));
            }
        };
        if let Err(err) = file.write_all(&buffer[..read]) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("写入更新文件失败：{err}"));
        }
        hasher.update(&buffer[..read]);
        downloaded += read as u64;
        if downloaded - last_reported >= 32 * 1024 || Some(downloaded) == total {
            last_reported = downloaded;
            progress(downloaded);
        }
    }
    if let Err(err) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("写入更新文件失败：{err}"));
    }
    drop(file);
    progress(downloaded);

    if let Some(expected) = info.asset.size.filter(|size| *size > 0) {
        if expected != downloaded {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "更新包大小不符（期望 {expected} 字节，实际 {downloaded} 字节）"
            ));
        }
    }
    let actual = hex::encode(hasher.finalize());
    let expected = info.asset.sha256.trim().to_ascii_lowercase();
    if actual != expected {
        let _ = fs::remove_file(&part_path);
        return Err("更新包校验失败（SHA-256 不匹配）".to_string());
    }
    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|err| format!("保存更新文件失败：{err}"))?;
    Ok(final_path)
}

/// `%APPDATA%\OopsHelper\update` — where downloaded executables are staged.
pub fn update_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper").join("update"))
}

fn apply_error_path() -> Option<PathBuf> {
    update_dir().map(|dir| dir.join("apply-error.log"))
}

/// Persist an apply failure so the next launch can surface it in Settings.
pub fn record_apply_error(message: &str) {
    let Some(path) = apply_error_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, message);
}

/// Read and clear the last apply error (shown once in Settings → 更新).
pub fn take_apply_error() -> Option<String> {
    let path = apply_error_path()?;
    let text = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Remove stale staged update files at startup (keeps `apply-error.log`).
pub fn cleanup_update_dir() {
    let Some(dir) = update_dir() else {
        return;
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|name| name == "apply-error.log") {
            continue;
        }
        let _ = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
    }
}

/// Arguments for the install helper mode
/// (`apply-helper.exe --apply-update <pid> <msi> <target>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyArgs {
    /// Process id of the old instance to wait for (None if unknown/invalid).
    pub wait_pid: Option<u32>,
    /// Downloaded MSI package to install.
    pub msi: PathBuf,
    /// Installed executable to restart after the MSI finishes.
    pub target: PathBuf,
}

pub fn parse_apply_args<I>(args: I) -> Option<ApplyArgs>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter().skip(1);
    if iter.next()? != APPLY_FLAG {
        return None;
    }
    let wait_pid = iter.next().and_then(|pid| pid.parse::<u32>().ok());
    let msi = iter.next()?;
    let target = iter.next()?;
    if msi.trim().is_empty() || target.trim().is_empty() {
        return None;
    }
    Some(ApplyArgs {
        wait_pid,
        msi: PathBuf::from(msi),
        target: PathBuf::from(target),
    })
}

/// Copy the current executable to the update directory and start it in
/// `--apply-update` mode. The helper waits for this process to exit, installs
/// the MSI silently and restarts the installed executable.
pub fn spawn_apply(msi: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|err| format!("无法定位当前程序：{err}"))?;
    let dir = update_dir().ok_or_else(|| "无法确定更新目录（APPDATA 未设置）".to_string())?;
    fs::create_dir_all(&dir).map_err(|err| format!("创建更新目录失败：{err}"))?;
    let helper = dir.join("apply-helper.exe");
    let _ = fs::remove_file(&helper);
    fs::copy(&current, &helper).map_err(|err| format!("准备更新程序失败：{err}"))?;
    let pid = std::process::id();
    let mut command = std::process::Command::new(&helper);
    command
        .arg(APPLY_FLAG)
        .arg(pid.to_string())
        .arg(msi)
        .arg(&current);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("启动更新程序失败：{err}"))
}

#[cfg(windows)]
fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    unsafe extern "system" {
        fn OpenProcess(
            desired_access: u32,
            inherit_handle: i32,
            process_id: u32,
        ) -> *mut core::ffi::c_void;
        fn WaitForSingleObject(handle: *mut core::ffi::c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        // Process already exited.
        return true;
    }
    let result = unsafe { WaitForSingleObject(handle, timeout.as_millis() as u32) };
    unsafe { CloseHandle(handle) };
    result == WAIT_OBJECT_0
}

#[cfg(not(windows))]
fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Helper mode: wait for the old instance, install the MSI silently and
/// restart the installed executable. Returns an error message when the
/// installation failed.
pub fn apply_update(args: &ApplyArgs) -> Result<(), String> {
    if let Some(pid) = args.wait_pid {
        wait_for_process_exit(pid, Duration::from_secs(30));
    }
    let status = std::process::Command::new("msiexec.exe")
        .arg("/i")
        .arg(&args.msi)
        .arg("/qn")
        .arg("/norestart")
        .status()
        .map_err(|err| format!("启动 MSI 安装失败：{err}"))?;
    let code = status.code().unwrap_or(-1);
    if code != 0 && code != 3010 {
        return Err(format!("MSI 安装失败（退出码 {code}）"));
    }
    // Prefer the MSI's fixed per-user install location so users upgrading from
    // an older portable/single-file build restart the newly installed version.
    let installed = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|dir| dir.join("Programs").join("OopsHelper").join("OopsHelper.exe"))
        .filter(|path| path.exists());
    let restart = installed.unwrap_or_else(|| args.target.clone());
    if !restart.exists() {
        return Err(format!("安装完成后找不到程序：{}", restart.display()));
    }
    let mut command = std::process::Command::new(&restart);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("启动新版本失败：{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;

    fn serve_once(status: u16, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        });
        format!("http://{addr}")
    }

    fn manifest_json(version: &str, sha256: &str, size: usize, url: &str) -> String {
        serde_json::json!({
            "version": version,
            "tag": format!("v{version}"),
            "pub_date": "2026-12-21T00:00:00Z",
            "notes": "## 修复\n- 测试更新",
            "assets": {
                "windows-x86_64": { "url": url, "sha256": sha256, "size": size }
            }
        })
        .to_string()
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn version_comparison_handles_prefixes_and_suffixes() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.1.0-dev.4"), Some((0, 1, 0)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("abc"), None);
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("invalid", "0.1.0"));
    }

    #[test]
    fn check_from_url_reports_newer_release_and_ignores_same_version() {
        let asset_bytes = b"new-exe-bytes".to_vec();
        let sha = sha256_hex(&asset_bytes);
        let asset_url = "https://example.com/OopsHelper.exe";

        let body = manifest_json("0.1.1", &sha, asset_bytes.len(), asset_url);
        let base = serve_once(200, body.into_bytes());
        let info = check_from_url(&base, "0.1.0").unwrap().expect("update");
        assert_eq!(info.version, "0.1.1");
        assert_eq!(info.notes, "## 修复\n- 测试更新");
        assert_eq!(info.asset.url, asset_url);
        assert_eq!(info.asset.sha256, sha);

        let body = manifest_json("0.1.0", &sha, asset_bytes.len(), asset_url);
        let base = serve_once(200, body.into_bytes());
        assert!(check_from_url(&base, "0.1.0").unwrap().is_none());

        let base = serve_once(404, b"{}".to_vec());
        assert!(check_from_url(&base, "0.1.0").unwrap_err().contains("尚未发布"));
    }

    #[test]
    fn download_update_verifies_sha256_and_reports_progress() {
        let payload = vec![7u8; 150_000];
        let sha = sha256_hex(&payload);
        let base = serve_once(200, payload.clone());
        let url = format!("{base}/OopsHelper.exe");
        let info = UpdateInfo {
            version: "0.1.1".into(),
            notes: String::new(),
            pub_date: None,
            asset: UpdateAsset {
                url,
                sha256: sha,
                size: Some(payload.len() as u64),
            },
        };
        let dir = std::env::temp_dir().join(format!("oopshelper-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cancel = AtomicBool::new(false);
        let seen = Arc::new(std::sync::Mutex::new(0u64));
        let seen_ref = seen.clone();
        let path = download_update(&info, &dir, &cancel, move |bytes| {
            *seen_ref.lock().unwrap() = bytes;
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), payload);
        assert_eq!(*seen.lock().unwrap(), payload.len() as u64);
        assert_eq!(path.file_name().unwrap(), "OopsHelper-0.1.1.msi");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_update_rejects_bad_hash_and_cancellation() {
        let payload = b"tampered".to_vec();
        let base = serve_once(200, payload.clone());
        let info = UpdateInfo {
            version: "0.1.1".into(),
            notes: String::new(),
            pub_date: None,
            asset: UpdateAsset {
                url: format!("{base}/OopsHelper.exe"),
                sha256: "0".repeat(64),
                size: None,
            },
        };
        let dir = std::env::temp_dir().join(format!(
            "oopshelper-updater-badhash-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cancel = AtomicBool::new(false);
        let err = download_update(&info, &dir, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("SHA-256"));
        assert!(!dir.join("OopsHelper-0.1.1.msi").exists());
        assert!(!dir.join("OopsHelper-0.1.1.msi.part").exists());

        let payload = b"cancelled".to_vec();
        let base = serve_once(200, payload);
        let info = UpdateInfo {
            version: "0.1.2".into(),
            notes: String::new(),
            pub_date: None,
            asset: UpdateAsset {
                url: format!("{base}/OopsHelper.exe"),
                sha256: "0".repeat(64),
                size: None,
            },
        };
        let cancel = AtomicBool::new(true);
        let err = download_update(&info, &dir, &cancel, |_| {}).unwrap_err();
        assert_eq!(err, CANCELLED);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_args_parse_msi_and_target() {
        let parsed = parse_apply_args(
            [
                "apply-helper.exe",
                "--apply-update",
                "1234",
                "C:/updates/OopsHelper.msi",
                "C:/app/OopsHelper.exe",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();
        assert_eq!(parsed.wait_pid, Some(1234));
        assert_eq!(parsed.msi, PathBuf::from("C:/updates/OopsHelper.msi"));
        assert_eq!(parsed.target, PathBuf::from("C:/app/OopsHelper.exe"));
        assert!(parse_apply_args(["OopsHelper.exe"].into_iter().map(String::from)).is_none());
        assert!(
            parse_apply_args(
                ["OopsHelper.exe", "--apply-update", "1234", "C:/updates/OopsHelper.msi"]
                    .into_iter()
                    .map(String::from)
            )
            .is_none()
        );
    }
}
