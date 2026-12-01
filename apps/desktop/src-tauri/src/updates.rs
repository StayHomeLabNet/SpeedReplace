use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager};
use tempfile::NamedTempFile;
use url::Url;

const GITHUB_RELEASES_LIST_API: &str =
    "https://api.github.com/repos/StayHomeLabNet/SpeedReplace/releases?per_page=30";
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/StayHomeLabNet/SpeedReplace/releases/latest";
const ALLOWED_GITHUB_REPO_PREFIX: &str = "/stayhomelabnet/speedreplace/";

#[derive(Default)]
pub struct UpdateManagerState {
    download_cancel: Arc<AtomicBool>,
    last_etag: Mutex<Option<String>>,
    cached_info: Mutex<Option<AppUpdateInfo>>,
    pending_update_on_exit: Mutex<Option<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub platform: String,
    pub kind: String,
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateTrack {
    pub major: u64,
    pub channel_label: String,
    pub latest_version: String,
    pub has_update: bool,
    pub is_current_major: bool,
    pub is_major_upgrade: bool,
    pub release_url: String,
    pub release_name: String,
    pub published_at: Option<String>,
    pub notes: String,
    pub download_url: Option<String>,
    pub auto_update_url: Option<String>,
    pub can_in_place_update: bool,
    pub assets: Vec<AppUpdateAsset>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    pub release_name: String,
    pub published_at: Option<String>,
    pub notes: String,
    pub download_url: Option<String>,
    pub auto_update_url: Option<String>,
    pub can_in_place_update: bool,
    pub assets: Vec<AppUpdateAsset>,
    #[serde(default)]
    pub tracks: Vec<AppUpdateTrack>,
    pub checked_at_ms: u64,
    pub etag: Option<String>,
    pub not_modified: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateProgressEvent {
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub file_path: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateDownloadResult {
    pub file_path: String,
    pub file_name: String,
    pub bytes: u64,
    pub can_auto_apply: bool,
    pub sha256: String,
    pub verified: bool,
}

#[derive(Clone, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Clone, Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    name: Option<String>,
    html_url: String,
    published_at: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

struct HttpGetResult {
    status: u16,
    etag: Option<String>,
    body: Vec<u8>,
}

pub fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver_tuple(current), parse_semver_tuple(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

pub fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    if hex_part.len() == 64 && hex_part.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Some(hex_part)
    } else {
        None
    }
}

pub fn parse_sha256sums_entry(contents: &str, file_name: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next().and_then(normalize_sha256_hex) else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let clean_name = raw_name
            .trim_start_matches('*')
            .rsplit('/')
            .next()
            .unwrap_or(raw_name);
        if clean_name == file_name {
            return Some(hash);
        }
    }
    None
}

pub fn is_allowed_update_download_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str().map(|host| host.to_ascii_lowercase()) else {
        return false;
    };
    match host.as_str() {
        "github.com" => parsed
            .path()
            .to_ascii_lowercase()
            .starts_with(ALLOWED_GITHUB_REPO_PREFIX),
        "objects.githubusercontent.com"
        | "release-assets.githubusercontent.com"
        | "github-releases.githubusercontent.com" => true,
        _ => false,
    }
}

pub fn is_allowed_external_browser_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str().map(|host| host.to_ascii_lowercase()) else {
        return false;
    };
    match host.as_str() {
        "github.com" => parsed
            .path()
            .to_ascii_lowercase()
            .starts_with("/stayhomelabnet/"),
        "stayhomelab.net" | "www.stayhomelab.net" => true,
        _ => false,
    }
}

fn is_cli_binary_name(lower: &str) -> bool {
    lower.starts_with("speedreplace-windows-")
        || lower.starts_with("speedreplace-linux-")
        || lower.starts_with("speedreplace-macos-")
}

pub fn classify_asset(name: &str) -> (String, String) {
    let lower = name.to_ascii_lowercase();
    if lower == "sha256sums.txt" {
        ("other".into(), "checksums".into())
    } else if is_cli_binary_name(&lower) {
        let platform = if lower.contains("windows") {
            "windows"
        } else if lower.contains("macos") {
            "macos"
        } else {
            "linux"
        };
        (platform.into(), "cli".into())
    } else if lower.ends_with(".app.tar.gz") {
        ("macos".into(), "app-archive".into())
    } else if lower.ends_with(".dmg") {
        ("macos".into(), "dmg".into())
    } else if lower.ends_with("-setup.exe") || lower.ends_with(".exe") {
        ("windows".into(), "exe".into())
    } else if lower.ends_with(".msi") {
        ("windows".into(), "msi".into())
    } else if lower.ends_with(".appimage") {
        ("linux".into(), "appimage".into())
    } else if lower.ends_with(".deb") {
        ("linux".into(), "deb".into())
    } else {
        ("other".into(), "other".into())
    }
}

fn pick_installer_url_for_os(
    assets: &[GithubAsset],
    os: &str,
    auto_prefer: bool,
) -> Option<String> {
    let preferred_exts: &[&str] = match (os, auto_prefer) {
        ("macos", true) => &[".app.tar.gz", ".dmg"],
        ("macos", false) => &[".dmg", ".app.tar.gz"],
        ("windows", _) => &["-setup.exe", ".msi", ".exe"],
        ("linux", _) => &[".appimage", ".deb"],
        _ => &[],
    };
    for ext in preferred_exts {
        if let Some(found) = assets.iter().find(|asset| {
            let lower = asset.name.to_ascii_lowercase();
            !is_cli_binary_name(&lower) && lower.ends_with(ext)
        }) {
            return Some(found.browser_download_url.clone());
        }
    }
    None
}

fn current_os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn resolve_downloads_dir(app: &tauri::AppHandle) -> PathBuf {
    if let Ok(downloads) = app.path().download_dir()
        && (downloads.is_dir() || fs::create_dir_all(&downloads).is_ok())
    {
        return downloads;
    }

    #[cfg(target_os = "windows")]
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let home = std::env::var_os("HOME").map(PathBuf::from);

    if let Some(home_dir) = home {
        let downloads = home_dir.join("Downloads");
        if downloads.is_dir() || fs::create_dir_all(&downloads).is_ok() {
            return downloads;
        }
    }
    std::env::temp_dir()
}

pub fn sanitize_download_file_name(raw: &str) -> String {
    let base = raw
        .rsplit('/')
        .next()
        .unwrap_or(raw)
        .split('?')
        .next()
        .unwrap_or(raw)
        .trim();
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "SpeedReplace-Update.bin".into()
    } else {
        trimmed.into()
    }
}

fn emit_update_progress(app: &tauri::AppHandle, event: AppUpdateProgressEvent) {
    let _ = app.emit("app-update-progress", event);
}

fn curl_command() -> Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new("curl.exe");
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new("curl")
    }
}

fn extract_etag_header(raw_headers: &str) -> Option<String> {
    let mut last_etag = None;
    for line in raw_headers.lines() {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("etag")
        {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                last_etag = Some(trimmed.to_owned());
            }
        }
    }
    last_etag
}

fn http_get_github_json(url: &str, if_none_match: Option<&str>) -> Result<HttpGetResult, String> {
    let headers_temp = NamedTempFile::new().map_err(|err| format!("Temp file error: {err}"))?;
    let body_temp = NamedTempFile::new().map_err(|err| format!("Temp file error: {err}"))?;
    let user_agent = format!("User-Agent: SpeedReplace/{}", env!("CARGO_PKG_VERSION"));

    let mut command = curl_command();
    command.args([
        "-sS",
        "--proto",
        "=https",
        "-L",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "10",
        "--max-time",
        "20",
        "-D",
    ]);
    command.arg(headers_temp.path());
    command.arg("-o");
    command.arg(body_temp.path());
    command.args([
        "-w",
        "%{http_code}",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        &user_agent,
    ]);
    if let Some(etag) = if_none_match {
        command.args(["-H", &format!("If-None-Match: {etag}")]);
    }
    command.args(["--", url]);

    let output = command
        .output()
        .map_err(|err| format!("Update check request failed: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Update check request failed: {}", stderr.trim()));
    }
    let status_text = String::from_utf8_lossy(&output.stdout);
    let status = status_text
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("Unexpected HTTP status output: {}", status_text.trim()))?;
    let raw_headers = fs::read_to_string(headers_temp.path()).unwrap_or_default();
    let etag = extract_etag_header(&raw_headers);
    let body = fs::read(body_temp.path()).unwrap_or_default();
    Ok(HttpGetResult { status, etag, body })
}

fn http_get_allowlisted_text(url: &str) -> Option<String> {
    if !is_allowed_update_download_url(url) {
        return None;
    }
    let body_temp = NamedTempFile::new().ok()?;
    let user_agent = format!("User-Agent: SpeedReplace/{}", env!("CARGO_PKG_VERSION"));
    let mut command = curl_command();
    command.args([
        "-sS",
        "-f",
        "--proto",
        "=https",
        "-L",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "10",
        "--max-time",
        "20",
        "-H",
        &user_agent,
        "-o",
    ]);
    command.arg(body_temp.path());
    command.args(["-w", "%{url_effective}", "--", url]);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let effective = String::from_utf8_lossy(&output.stdout);
    if !is_allowed_update_download_url(effective.trim()) {
        return None;
    }
    fs::read_to_string(body_temp.path()).ok()
}

fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file =
        fs::File::open(path).map_err(|err| format!("Failed to open downloaded file: {err}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|err| format!("Failed reading downloaded file: {err}"))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn build_track_from_release(
    release: &GithubReleaseResponse,
    current_version: &str,
    current_major: u64,
    os_name: &str,
) -> Option<AppUpdateTrack> {
    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_owned();
    let (major, _, _) = parse_semver_tuple(&latest_version)?;
    let is_current_major = major == current_major;
    let is_major_upgrade = major > current_major;
    let has_update = is_newer_version(current_version, &latest_version);
    let download_url = pick_installer_url_for_os(&release.assets, os_name, false);
    let auto_update_url = pick_installer_url_for_os(&release.assets, os_name, true);
    let can_in_place_update = auto_update_url.is_some();

    let assets: Vec<AppUpdateAsset> = release
        .assets
        .iter()
        .map(|asset| {
            let (platform, kind) = classify_asset(&asset.name);
            AppUpdateAsset {
                name: asset.name.clone(),
                download_url: asset.browser_download_url.clone(),
                size: asset.size,
                platform,
                kind,
                digest: asset.digest.clone(),
            }
        })
        .collect();

    Some(AppUpdateTrack {
        major,
        channel_label: format!("v{major}.x"),
        latest_version,
        has_update,
        is_current_major,
        is_major_upgrade,
        release_url: release.html_url.clone(),
        release_name: release
            .name
            .clone()
            .unwrap_or_else(|| release.tag_name.clone()),
        published_at: release.published_at.clone(),
        notes: release.body.clone().unwrap_or_default(),
        download_url,
        auto_update_url,
        can_in_place_update,
        assets,
    })
}

fn group_releases_into_major_tracks(
    releases: &[GithubReleaseResponse],
    current_version: &str,
    os_name: &str,
) -> Vec<AppUpdateTrack> {
    let current_major = parse_semver_tuple(current_version).map_or(1, |(major, _, _)| major);
    let mut best_by_major: BTreeMap<u64, ((u64, u64, u64), AppUpdateTrack)> = BTreeMap::new();

    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(tuple) = parse_semver_tuple(&release.tag_name) else {
            continue;
        };
        let Some(track) =
            build_track_from_release(release, current_version, current_major, os_name)
        else {
            continue;
        };
        let should_replace = best_by_major
            .get(&track.major)
            .is_none_or(|(existing_tuple, _)| tuple > *existing_tuple);
        if should_replace {
            best_by_major.insert(track.major, (tuple, track));
        }
    }

    best_by_major
        .into_values()
        .map(|(_, track)| track)
        .collect()
}

fn parse_and_cache_release(
    state: &UpdateManagerState,
    current_version: String,
    response: HttpGetResult,
) -> Result<AppUpdateInfo, String> {
    let releases: Vec<GithubReleaseResponse> =
        if let Ok(list) = serde_json::from_slice::<Vec<GithubReleaseResponse>>(&response.body) {
            list
        } else if let Ok(single) = serde_json::from_slice::<GithubReleaseResponse>(&response.body) {
            vec![single]
        } else {
            return Err("Failed to parse GitHub releases JSON".into());
        };

    let os_name = current_os_name();
    let tracks = group_releases_into_major_tracks(&releases, &current_version, os_name);
    let current_major = parse_semver_tuple(&current_version).map_or(1, |(major, _, _)| major);

    let primary_track = tracks
        .iter()
        .find(|track| track.major == current_major && track.has_update)
        .or_else(|| tracks.iter().rev().find(|track| track.has_update))
        .or_else(|| tracks.iter().find(|track| track.major == current_major))
        .or_else(|| tracks.last())
        .cloned()
        .ok_or_else(|| "No valid release tags found on GitHub.".to_owned())?;

    let info = AppUpdateInfo {
        current_version,
        latest_version: primary_track.latest_version.clone(),
        has_update: primary_track.has_update,
        release_url: primary_track.release_url.clone(),
        release_name: primary_track.release_name.clone(),
        published_at: primary_track.published_at.clone(),
        notes: primary_track.notes.clone(),
        download_url: primary_track.download_url.clone(),
        auto_update_url: primary_track.auto_update_url.clone(),
        can_in_place_update: primary_track.can_in_place_update,
        assets: primary_track.assets.clone(),
        tracks,
        checked_at_ms: now_epoch_ms(),
        etag: response.etag.clone(),
        not_modified: false,
    };

    if let Ok(mut guard) = state.last_etag.lock() {
        *guard = response.etag;
    }
    if let Ok(mut guard) = state.cached_info.lock() {
        *guard = Some(info.clone());
    }

    Ok(info)
}

#[tauri::command]
pub async fn check_app_updates(
    app: tauri::AppHandle,
    if_none_match: Option<String>,
) -> Result<AppUpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<UpdateManagerState>();
        let current_version = env!("CARGO_PKG_VERSION").to_owned();
        let effective_etag = if_none_match
            .filter(|value| !value.trim().is_empty())
            .or_else(|| state.last_etag.lock().ok().and_then(|guard| guard.clone()));

        let response = http_get_github_json(GITHUB_RELEASES_LIST_API, effective_etag.as_deref())?;
        if response.status == 304 {
            let now_ms = now_epoch_ms();
            if let Ok(mut guard) = state.cached_info.lock()
                && let Some(ref mut cached) = *guard
            {
                cached.checked_at_ms = now_ms;
                cached.not_modified = true;
                cached.current_version.clone_from(&current_version);
                cached.has_update = is_newer_version(&current_version, &cached.latest_version);
                return Ok(cached.clone());
            }
            let fresh = http_get_github_json(GITHUB_RELEASES_LIST_API, None)?;
            if !(200..300).contains(&fresh.status) {
                return Err(format!("GitHub API returned status {}", fresh.status));
            }
            return parse_and_cache_release(&state, current_version, fresh);
        }

        if !(200..300).contains(&response.status) {
            let fallback = http_get_github_json(GITHUB_LATEST_RELEASE_API, None)?;
            if !(200..300).contains(&fallback.status) {
                return Err(format!("GitHub API returned status {}", response.status));
            }
            return parse_and_cache_release(&state, current_version, fallback);
        }

        parse_and_cache_release(&state, current_version, response)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
pub fn cancel_app_update_download(
    state: tauri::State<'_, UpdateManagerState>,
) -> Result<bool, String> {
    state.download_cancel.store(true, Ordering::SeqCst);
    Ok(true)
}

fn is_allowed_update_extension(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    if is_cli_binary_name(&lower) {
        return false;
    }
    [
        ".app.tar.gz",
        ".dmg",
        "-setup.exe",
        ".exe",
        ".msi",
        ".appimage",
        ".deb",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn is_allowed_downloaded_artifact(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    is_allowed_update_extension(file_name)
        || is_cli_binary_name(&lower)
        || lower == "sha256sums.txt"
}

fn validate_file_in_downloads_dir(
    file_path: &str,
    downloads_dir: &Path,
    require_installer: bool,
) -> Result<PathBuf, String> {
    let target = PathBuf::from(file_path)
        .canonicalize()
        .map_err(|_| format!("Downloaded file not found: {file_path}"))?;
    if !target.is_file() {
        return Err("Update path must be a regular file".into());
    }
    let allowed_root = downloads_dir
        .canonicalize()
        .unwrap_or_else(|_| downloads_dir.to_path_buf());
    if !target.starts_with(&allowed_root) {
        return Err(
            "Update blocked: file path must reside inside the official Downloads directory.".into(),
        );
    }
    let name = target
        .file_name()
        .and_then(|item| item.to_str())
        .unwrap_or("");
    let allowed = if require_installer {
        is_allowed_update_extension(name)
    } else {
        is_allowed_downloaded_artifact(name)
    };
    if !allowed {
        return Err(format!(
            "Update blocked: unsupported installer file ({name})"
        ));
    }
    Ok(target)
}

#[tauri::command]
pub fn schedule_app_update_on_exit(
    app: tauri::AppHandle,
    state: tauri::State<'_, UpdateManagerState>,
    file_path: Option<String>,
) -> Result<Option<String>, String> {
    let validated = if let Some(ref raw_path) = file_path {
        let downloads_dir = resolve_downloads_dir(&app);
        let canonical = validate_file_in_downloads_dir(raw_path, &downloads_dir, true)?;
        Some(canonical.to_string_lossy().into_owned())
    } else {
        None
    };
    if let Ok(mut guard) = state.pending_update_on_exit.lock() {
        *guard = validated.clone();
    }
    Ok(validated)
}

#[tauri::command]
pub fn check_file_exists_local(app: tauri::AppHandle, path: String) -> bool {
    if path.trim().is_empty() {
        return false;
    }
    let downloads_dir = resolve_downloads_dir(&app);
    validate_file_in_downloads_dir(&path, &downloads_dir, false).is_ok()
}

fn can_auto_apply_for_os(file_name: &str, os: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    if is_cli_binary_name(&lower) {
        return false;
    }
    match os {
        "macos" => lower.ends_with(".app.tar.gz") || lower.ends_with(".dmg"),
        "windows" => lower.ends_with(".exe") || lower.ends_with(".msi"),
        "linux" => lower.ends_with(".appimage") || lower.ends_with(".deb"),
        _ => false,
    }
}

fn compute_percent(downloaded: u64, total: u64) -> Option<u8> {
    let pct = downloaded.saturating_mul(100).checked_div(total)?;
    Some(pct.min(100) as u8)
}

fn lookup_cached_asset_metadata(
    state: &UpdateManagerState,
    url: &str,
) -> (Option<u64>, Option<String>, Option<String>) {
    let Ok(guard) = state.cached_info.lock() else {
        return (None, None, None);
    };
    let Some(info) = guard.as_ref() else {
        return (None, None, None);
    };
    for track in &info.tracks {
        if let Some(asset) = track.assets.iter().find(|item| item.download_url == url) {
            let sums_url = track
                .assets
                .iter()
                .find(|item| item.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
                .map(|item| item.download_url.clone());
            let size = (asset.size > 0).then_some(asset.size);
            let digest = asset.digest.as_deref().and_then(normalize_sha256_hex);
            return (size, digest, sums_url);
        }
    }
    if let Some(asset) = info.assets.iter().find(|item| item.download_url == url) {
        let sums_url = info
            .assets
            .iter()
            .find(|item| item.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
            .map(|item| item.download_url.clone());
        let size = (asset.size > 0).then_some(asset.size);
        let digest = asset.digest.as_deref().and_then(normalize_sha256_hex);
        return (size, digest, sums_url);
    }
    (None, None, None)
}

#[tauri::command]
pub async fn download_app_update(
    app: tauri::AppHandle,
    url: String,
    file_name: Option<String>,
    expected_sha256: Option<String>,
) -> Result<AppUpdateDownloadResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<UpdateManagerState>();
        let trimmed_url = url.trim().to_owned();
        if !is_allowed_update_download_url(&trimmed_url) {
            return Err("Download blocked: URL must use official GitHub Releases.".into());
        }

        let resolved_name = file_name
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map_or_else(
                || sanitize_download_file_name(&trimmed_url),
                sanitize_download_file_name,
            );
        if !is_allowed_downloaded_artifact(&resolved_name) {
            return Err(format!(
                "Download blocked: unsupported release asset ({resolved_name})"
            ));
        }

        let (total_bytes, cached_digest, sums_url) =
            lookup_cached_asset_metadata(&state, &trimmed_url);
        let mut expected_hex = expected_sha256
            .as_deref()
            .and_then(normalize_sha256_hex)
            .or(cached_digest);

        if expected_hex.is_none()
            && !resolved_name.eq_ignore_ascii_case("SHA256SUMS.txt")
            && let Some(checksum_url) = sums_url
            && let Some(sums_text) = http_get_allowlisted_text(&checksum_url)
        {
            expected_hex = parse_sha256sums_entry(&sums_text, &resolved_name);
        }

        state.download_cancel.store(false, Ordering::SeqCst);

        let downloads_dir = resolve_downloads_dir(&app);
        let dest_path = downloads_dir.join(&resolved_name);
        let part_path = downloads_dir.join(format!("{resolved_name}.part"));
        let _ = fs::remove_file(&part_path);

        emit_update_progress(
            &app,
            AppUpdateProgressEvent {
                phase: "downloading".into(),
                downloaded_bytes: 0,
                total_bytes,
                percent: Some(0),
                file_path: None,
                message: format!("Downloading {resolved_name}..."),
            },
        );

        let user_agent = format!("User-Agent: SpeedReplace/{}", env!("CARGO_PKG_VERSION"));
        let mut command = curl_command();
        command.args([
            "-sS",
            "-f",
            "--proto",
            "=https",
            "-L",
            "--max-redirs",
            "5",
            "--connect-timeout",
            "15",
            "--max-time",
            "600",
            "-H",
            &user_agent,
            "-o",
        ]);
        command.arg(&part_path);
        command.args(["-w", "%{url_effective}", "--", &trimmed_url]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = command
            .spawn()
            .map_err(|err| format!("Failed to start update download: {err}"))?;

        loop {
            if state.download_cancel.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_file(&part_path);
                let current_bytes = fs::metadata(&part_path).map_or(0, |meta| meta.len());
                emit_update_progress(
                    &app,
                    AppUpdateProgressEvent {
                        phase: "cancelled".into(),
                        downloaded_bytes: current_bytes,
                        total_bytes,
                        percent: None,
                        file_path: None,
                        message: "Download cancelled".into(),
                    },
                );
                return Err("Download cancelled by user".into());
            }

            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    let downloaded_bytes = fs::metadata(&part_path).map_or(0, |meta| meta.len());
                    let percent = total_bytes.and_then(|t| compute_percent(downloaded_bytes, t));
                    emit_update_progress(
                        &app,
                        AppUpdateProgressEvent {
                            phase: "downloading".into(),
                            downloaded_bytes,
                            total_bytes,
                            percent,
                            file_path: None,
                            message: format!("Downloading {resolved_name}..."),
                        },
                    );
                    std::thread::sleep(Duration::from_millis(80));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = fs::remove_file(&part_path);
                    return Err(format!("Download process error: {err}"));
                }
            }
        }

        let output = child
            .wait_with_output()
            .map_err(|err| format!("Failed waiting for download completion: {err}"))?;
        if !output.status.success() {
            let _ = fs::remove_file(&part_path);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("Download failed: {}", stderr.trim()));
        }

        let effective_url = String::from_utf8_lossy(&output.stdout);
        if !is_allowed_update_download_url(effective_url.trim()) {
            let _ = fs::remove_file(&part_path);
            return Err("Redirect blocked: URL outside official GitHub Releases allowlist.".into());
        }

        let downloaded_bytes = fs::metadata(&part_path)
            .map_err(|err| format!("Downloaded file is missing: {err}"))?
            .len();

        emit_update_progress(
            &app,
            AppUpdateProgressEvent {
                phase: "verifying".into(),
                downloaded_bytes,
                total_bytes: Some(downloaded_bytes),
                percent: Some(100),
                file_path: None,
                message: "Verifying SHA-256 checksum...".into(),
            },
        );

        let computed_sha256 = compute_file_sha256(&part_path)?;
        let mut verified = false;
        if let Some(expected) = expected_hex {
            if computed_sha256 != expected {
                let _ = fs::remove_file(&part_path);
                emit_update_progress(
                    &app,
                    AppUpdateProgressEvent {
                        phase: "error".into(),
                        downloaded_bytes,
                        total_bytes: Some(downloaded_bytes),
                        percent: None,
                        file_path: None,
                        message: "SHA-256 checksum mismatch".into(),
                    },
                );
                return Err(format!(
                    "SHA-256 mismatch (expected {}, got {}). File was removed.",
                    &expected[..12],
                    &computed_sha256[..12]
                ));
            }
            verified = true;
        }

        if dest_path.exists() {
            let _ = fs::remove_file(&dest_path);
        }
        fs::rename(&part_path, &dest_path)
            .map_err(|err| format!("Failed to finalize downloaded file: {err}"))?;

        #[cfg(unix)]
        if resolved_name.to_ascii_lowercase().ends_with(".appimage") {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&dest_path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&dest_path, perms);
            }
        }

        let final_path = dest_path.to_string_lossy().into_owned();
        let can_auto_apply = can_auto_apply_for_os(&resolved_name, current_os_name());

        emit_update_progress(
            &app,
            AppUpdateProgressEvent {
                phase: "ready".into(),
                downloaded_bytes,
                total_bytes: Some(downloaded_bytes),
                percent: Some(100),
                file_path: Some(final_path.clone()),
                message: format!("Downloaded {resolved_name}"),
            },
        );

        Ok(AppUpdateDownloadResult {
            file_path: final_path,
            file_name: resolved_name,
            bytes: downloaded_bytes,
            can_auto_apply,
            sha256: computed_sha256,
            verified,
        })
    })
    .await
    .map_err(|err| err.to_string())?
}

#[cfg(target_os = "macos")]
fn locate_current_macos_app_bundle() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            if ancestor
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
            {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    let default_app = PathBuf::from("/Applications/SpeedReplace.app");
    default_app.exists().then_some(default_app)
}

#[cfg(target_os = "macos")]
fn find_extracted_app_bundle(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
            {
                return Some(path);
            }
            if let Some(nested) = find_extracted_app_bundle(&path) {
                return Some(nested);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn build_atomic_macos_swap_script() -> &'static str {
    r#"
sleep 0.7
SRC="$1"
DST="$2"
RELAUNCH="$3"
BAK="${DST}.bak.$$"
rm -rf "$BAK"
if [ -d "$DST" ]; then
  if ! mv "$DST" "$BAK"; then
    exit 1
  fi
fi
if mv "$SRC" "$DST"; then
  rm -rf "$BAK"
  xattr -cr "$DST" >/dev/null 2>&1 || true
  if [ "$RELAUNCH" = "1" ]; then
    open -n "$DST"
  fi
else
  if [ -d "$BAK" ]; then
    mv "$BAK" "$DST" >/dev/null 2>&1 || true
  fi
  exit 1
fi
"#
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn build_atomic_linux_appimage_swap_script() -> &'static str {
    r#"
sleep 0.7
SRC="$1"
DST="$2"
RELAUNCH="$3"
TMP="${DST}.new.$$"
BAK="${DST}.bak.$$"
rm -f "$TMP" "$BAK"
if ! cp "$SRC" "$TMP"; then
  exit 1
fi
chmod 755 "$TMP" 2>/dev/null || true
if [ -e "$DST" ]; then
  cp -p "$DST" "$BAK" 2>/dev/null || true
fi
if mv -f "$TMP" "$DST"; then
  rm -f "$BAK"
  if [ "$RELAUNCH" = "1" ]; then
    "$DST" >/dev/null 2>&1 &
  fi
else
  rm -f "$TMP"
  if [ -e "$BAK" ]; then
    mv -f "$BAK" "$DST" >/dev/null 2>&1 || true
  fi
  exit 1
fi
"#
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_update_launch_ps(file_path: &str, is_msi: bool, delay_ms: u64) -> String {
    let escaped = file_path.replace('\'', "''");
    if is_msi {
        let sleep = format!("Start-Sleep -Milliseconds {delay_ms}");
        format!("{sleep}; Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', '{escaped}')")
    } else {
        format!("Start-Sleep -Milliseconds {delay_ms}; Start-Process -FilePath '{escaped}'")
    }
}

#[cfg(any(target_os = "macos", test))]
pub fn validate_tar_listing_safe(listing: &str) -> Result<(), String> {
    use std::path::Component;
    for entry in listing.lines() {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/')
            || Path::new(trimmed)
                .components()
                .any(|comp| matches!(comp, Component::ParentDir | Component::RootDir))
        {
            return Err(format!(
                "Update blocked: archive contains unsafe entry '{trimmed}'"
            ));
        }
    }
    Ok(())
}

fn apply_update_internal(
    app: Option<&tauri::AppHandle>,
    file_path: &str,
    restart_app: bool,
    exit_after_spawn: bool,
) -> Result<String, String> {
    let path = if let Some(handle) = app {
        let downloads_dir = resolve_downloads_dir(handle);
        validate_file_in_downloads_dir(file_path, &downloads_dir, true)?
    } else {
        let canonical = PathBuf::from(file_path)
            .canonicalize()
            .map_err(|_| format!("Downloaded update file not found: {file_path}"))?;
        let name = canonical
            .file_name()
            .and_then(|item| item.to_str())
            .unwrap_or("");
        if !canonical.is_file() || !is_allowed_update_extension(name) {
            return Err("Update blocked: invalid installer file".into());
        }
        canonical
    };

    let file_path_owned = path.to_string_lossy().into_owned();
    let file_path_str = file_path_owned.as_str();
    let lower = file_path_str.to_ascii_lowercase();

    #[cfg(target_os = "macos")]
    {
        if lower.ends_with(".app.tar.gz") {
            if let Some(handle) = app {
                emit_update_progress(
                    handle,
                    AppUpdateProgressEvent {
                        phase: "extracting".into(),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        percent: Some(100),
                        file_path: Some(file_path_str.to_owned()),
                        message: "Extracting update bundle...".into(),
                    },
                );
            }

            let staging_dir = tempfile::Builder::new()
                .prefix("speedreplace-update-")
                .tempdir()
                .map_err(|err| format!("Failed to create staging directory: {err}"))?
                .keep();

            let list_out = Command::new("tar")
                .args(["-tzf", file_path_str])
                .output()
                .map_err(|err| format!("Failed to inspect .app.tar.gz archive: {err}"))?;
            if !list_out.status.success() {
                return Err("Failed to inspect .app.tar.gz archive contents".into());
            }
            validate_tar_listing_safe(&String::from_utf8_lossy(&list_out.stdout))?;

            let tar_status = Command::new("tar")
                .args(["-xzf", file_path_str, "-C", &staging_dir.to_string_lossy()])
                .status()
                .map_err(|err| format!("Failed to extract update archive: {err}"))?;
            if !tar_status.success() {
                return Err("Failed to extract .app.tar.gz archive".into());
            }

            let extracted_app = find_extracted_app_bundle(&staging_dir)
                .ok_or_else(|| "Extracted archive did not contain an .app bundle".to_owned())?;

            let _ = Command::new("xattr")
                .args(["-cr", &extracted_app.to_string_lossy()])
                .status();

            if let Some(target_app) = locate_current_macos_app_bundle() {
                let target_parent_writable = target_app
                    .parent()
                    .and_then(|parent| fs::metadata(parent).ok())
                    .is_some_and(|meta| !meta.permissions().readonly());

                if target_parent_writable && (restart_app || !exit_after_spawn) {
                    if let Some(handle) = app {
                        emit_update_progress(
                            handle,
                            AppUpdateProgressEvent {
                                phase: "installing".into(),
                                downloaded_bytes: 0,
                                total_bytes: None,
                                percent: Some(100),
                                file_path: Some(target_app.to_string_lossy().into_owned()),
                                message: "Installing update...".into(),
                            },
                        );
                    }

                    Command::new("sh")
                        .arg("-c")
                        .arg(build_atomic_macos_swap_script())
                        .arg("speedreplace-updater")
                        .arg(&extracted_app)
                        .arg(&target_app)
                        .arg(if restart_app { "1" } else { "0" })
                        .spawn()
                        .map_err(|err| format!("Failed to launch update script: {err}"))?;

                    if exit_after_spawn && let Some(handle) = app {
                        let app_clone = handle.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(250));
                            app_clone.exit(0);
                        });
                    }
                    return Ok(target_app.to_string_lossy().into_owned());
                }
            }

            Command::new("open")
                .args(["-R", &extracted_app.to_string_lossy()])
                .spawn()
                .map_err(|err| format!("Failed to reveal extracted app: {err}"))?;
            return Ok(extracted_app.to_string_lossy().into_owned());
        }

        Command::new("open")
            .arg(file_path_str)
            .spawn()
            .map_err(|err| format!("Failed to open installer: {err}"))?;
        Ok(file_path_owned)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let is_msi = lower.ends_with(".msi");
        let delay_ms = if restart_app || !exit_after_spawn {
            900
        } else {
            0
        };
        let ps_cmd = build_windows_update_launch_ps(file_path_str, is_msi, delay_ms);
        let launched = Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();

        if launched.is_err() {
            if is_msi {
                Command::new("msiexec")
                    .args(["/i", file_path_str])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|err| format!("Failed to launch MSI installer: {err}"))?;
            } else {
                Command::new("explorer.exe")
                    .arg(file_path_str)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|err| format!("Failed to launch installer: {err}"))?;
            }
        }

        if restart_app
            && exit_after_spawn
            && let Some(handle) = app
        {
            let app_clone = handle.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(250));
                app_clone.exit(0);
            });
        }
        Ok(file_path_owned)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if lower.ends_with(".appimage") {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&path, perms);
            }
            if let Ok(current_appimage) = std::env::var("APPIMAGE") {
                let target_path = PathBuf::from(&current_appimage);
                let target_parent_writable = target_path
                    .parent()
                    .and_then(|parent| fs::metadata(parent).ok())
                    .is_some_and(|meta| !meta.permissions().readonly());

                if target_parent_writable {
                    Command::new("sh")
                        .arg("-c")
                        .arg(build_atomic_linux_appimage_swap_script())
                        .arg("speedreplace-updater")
                        .arg(&path)
                        .arg(&target_path)
                        .arg(if restart_app { "1" } else { "0" })
                        .spawn()
                        .map_err(|err| format!("Failed to launch AppImage updater: {err}"))?;

                    if exit_after_spawn && let Some(handle) = app {
                        let app_clone = handle.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(250));
                            app_clone.exit(0);
                        });
                    }
                    return Ok(current_appimage);
                }
            }
            if restart_app {
                Command::new("sh")
                    .arg("-c")
                    .arg("sleep 0.7; \"$1\" >/dev/null 2>&1 &")
                    .arg("speedreplace-updater")
                    .arg(&path)
                    .spawn()
                    .map_err(|err| format!("Failed to launch downloaded AppImage: {err}"))?;
                if exit_after_spawn && let Some(handle) = app {
                    let app_clone = handle.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(250));
                        app_clone.exit(0);
                    });
                }
                return Ok(file_path_owned);
            }
        }
        Command::new("xdg-open")
            .arg(file_path_str)
            .spawn()
            .map_err(|err| format!("Failed to open update package: {err}"))?;
        Ok(file_path_owned)
    }
}

#[tauri::command]
pub async fn apply_downloaded_app_update(
    app: tauri::AppHandle,
    file_path: String,
    restart_app: bool,
) -> Result<String, String> {
    apply_update_internal(Some(&app), &file_path, restart_app, restart_app)
}

#[tauri::command]
pub fn reveal_downloaded_update(app: tauri::AppHandle, file_path: String) -> Result<(), String> {
    let downloads_dir = resolve_downloads_dir(&app);
    let target = validate_file_in_downloads_dir(&file_path, &downloads_dir, false)?;

    #[cfg(target_os = "macos")]
    {
        let path_str = target.to_string_lossy().into_owned();
        Command::new("open")
            .args(["-R", &path_str])
            .spawn()
            .map_err(|err| format!("Failed to reveal in Finder: {err}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        let path_str = target.to_string_lossy().into_owned();
        Command::new("explorer.exe")
            .arg(format!("/select,{path_str}"))
            .spawn()
            .map_err(|err| format!("Failed to reveal in Explorer: {err}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = target
            .parent()
            .map_or_else(|| target.clone(), Path::to_path_buf);
        Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|err| format!("Failed to open Downloads folder: {err}"))?;
        Ok(())
    }
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_allowed_external_browser_url(trimmed) {
        return Err("Blocked opening URL outside official StayHomeLabNet domains.".into());
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(trimmed)
            .spawn()
            .map_err(|err| format!("Failed to open browser: {err}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let escaped = trimmed.replace('\'', "''");
        let ps_cmd = format!("Start-Process -FilePath '{escaped}'");
        Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|err| format!("Failed to open browser: {err}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map_err(|err| format!("Failed to open browser: {err}"))?;
        Ok(())
    }
}

pub fn run_pending_update_on_exit_sync(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<UpdateManagerState>() else {
        return;
    };
    let pending = state
        .pending_update_on_exit
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    if let Some(file_path) = pending {
        let _ = apply_update_internal(None, &file_path, false, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_strings_accurately() {
        assert!(is_newer_version("1.1.1", "1.2.0"));
        assert!(is_newer_version("1.1.1", "v1.2.0"));
        assert!(is_newer_version("1.2.0", "2.0.0"));
        assert!(!is_newer_version("1.2.0", "v1.2.0"));
        assert!(!is_newer_version("1.2.0", "1.1.9"));
        assert!(!is_newer_version("1.10.0", "1.9.9"));
    }

    #[test]
    fn enforces_official_github_download_allowlist() {
        let valid_dmg =
            "https://github.com/StayHomeLabNet/SpeedReplace/releases/download/v1.2.0/app.dmg";
        assert!(is_allowed_update_download_url(valid_dmg));
        assert!(is_allowed_update_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/12345"
        ));
        assert!(!is_allowed_update_download_url(
            "http://github.com/StayHomeLabNet/SpeedReplace/releases/download/v1.2.0/file.dmg"
        ));
        assert!(!is_allowed_update_download_url(
            "https://github.com/OtherUser/SpeedReplace/releases/download/v1.2.0/file.dmg"
        ));
        assert!(!is_allowed_update_download_url(
            "https://github.com.evil.com/StayHomeLabNet/SpeedReplace/file.dmg"
        ));
    }

    #[test]
    fn distinguishes_desktop_installers_from_cli_binaries() {
        let assets = vec![
            GithubAsset {
                name: "speedreplace-windows-x64.exe".into(),
                browser_download_url: "https://example.com/cli.exe".into(),
                size: 2_000_000,
                digest: None,
            },
            GithubAsset {
                name: "SpeedReplace_1.2.0_x64-setup.exe".into(),
                browser_download_url: "https://example.com/setup.exe".into(),
                size: 8_000_000,
                digest: None,
            },
            GithubAsset {
                name: "SpeedReplace_v1.2.0_macos-universal.app.tar.gz".into(),
                browser_download_url: "https://example.com/mac.app.tar.gz".into(),
                size: 9_000_000,
                digest: None,
            },
            GithubAsset {
                name: "SpeedReplace_1.2.0_universal.dmg".into(),
                browser_download_url: "https://example.com/mac.dmg".into(),
                size: 10_000_000,
                digest: None,
            },
        ];

        assert_eq!(
            classify_asset("speedreplace-windows-x64.exe"),
            ("windows".into(), "cli".into())
        );
        assert_eq!(
            pick_installer_url_for_os(&assets, "windows", true).as_deref(),
            Some("https://example.com/setup.exe")
        );
        assert_eq!(
            pick_installer_url_for_os(&assets, "macos", true).as_deref(),
            Some("https://example.com/mac.app.tar.gz")
        );
        assert_eq!(
            pick_installer_url_for_os(&assets, "macos", false).as_deref(),
            Some("https://example.com/mac.dmg")
        );
    }

    #[test]
    fn parses_sha256sums_entries_accurately() {
        let hash_a = "902be4c5d15dec9831dbd5c79161b15304277e0e03649f530205b78670986c28";
        let hash_b = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let sample = format!(
            "{hash_a}  SpeedReplace_1.2.0_x64-setup.exe\n{hash_b} *SpeedReplace_1.2.0_universal.dmg\n"
        );
        assert_eq!(
            parse_sha256sums_entry(&sample, "SpeedReplace_1.2.0_x64-setup.exe").as_deref(),
            Some(hash_a)
        );
        assert_eq!(
            parse_sha256sums_entry(&sample, "SpeedReplace_1.2.0_universal.dmg").as_deref(),
            Some(hash_b)
        );
        assert_eq!(parse_sha256sums_entry(&sample, "missing.exe"), None);
    }

    #[test]
    fn validates_tar_entries_and_update_paths() {
        let safe_tar = "SpeedReplace.app/\nSpeedReplace.app/Contents/MacOS/speedreplace\n";
        assert!(validate_tar_listing_safe(safe_tar).is_ok());
        assert!(validate_tar_listing_safe("../evil\n").is_err());
        assert!(validate_tar_listing_safe("/etc/passwd\n").is_err());

        let dir = tempfile::tempdir().unwrap();
        let dl = dir.path().join("downloads");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&dl).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let ok_installer = dl.join("SpeedReplace_1.2.0_x64-setup.exe");
        let cli_bin = dl.join("speedreplace-windows-x64.exe");
        let bad_script = dl.join("evil.sh");
        let outside_exe = outside.join("SpeedReplace_1.2.0_x64-setup.exe");
        fs::write(&ok_installer, b"ok").unwrap();
        fs::write(&cli_bin, b"cli").unwrap();
        fs::write(&bad_script, b"bad").unwrap();
        fs::write(&outside_exe, b"out").unwrap();

        assert!(validate_file_in_downloads_dir(&ok_installer.to_string_lossy(), &dl, true).is_ok());
        assert!(validate_file_in_downloads_dir(&cli_bin.to_string_lossy(), &dl, true).is_err());
        assert!(validate_file_in_downloads_dir(&cli_bin.to_string_lossy(), &dl, false).is_ok());
        assert!(validate_file_in_downloads_dir(&bad_script.to_string_lossy(), &dl, false).is_err());
        assert!(validate_file_in_downloads_dir(&outside_exe.to_string_lossy(), &dl, true).is_err());

        let ps = build_windows_update_launch_ps(r"C:\Users\O'Brien\setup.exe", false, 900);
        assert!(ps.contains("O''Brien"));
        let linux_sh = build_atomic_linux_appimage_swap_script();
        assert!(linux_sh.contains("mv -f \"$TMP\" \"$DST\""));
        let mac_sh = build_atomic_macos_swap_script();
        assert!(mac_sh.contains("open -n \"$DST\""));
    }
}
