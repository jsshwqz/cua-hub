//! Native `cua-hub update` self-updater, per-executable state tracker, MCP/tray
//! update notifier, and cross-platform Skill synchronizer.
//!
//! Key guarantees:
//! - **Zero GitHub API rate-limit dependency**: primary check uses the unrated
//!   `GET /releases/latest` 302 redirect header (`Location: .../releases/tag/vX.Y.Z`)
//!   and direct release download URLs, falling back to `api.github.com` only if
//!   redirect discovery fails.
//! - **Fail-closed SHA-256 verification**: `SHA256SUMS.txt` is mandatory.
//! - **Multi-Agent safe**: state (`~/.cua-hub/update-state.json`) and lock files
//!   are keyed **per executable path** so updating Agent A's binary never causes
//!   Agent B/C/D binaries (`PATH`, `npx` cache, DSH cache) to skip their own update.
//! - **Windows safe**: uses `%SystemRoot%\System32\tar.exe` with PowerShell
//!   `Expand-Archive` fallback (immune to Git Bash GNU `tar` failing on `.zip`)
//!   and PID-suffixed `.old.<pid>` backup names for consecutive hot-swaps.
//! - **Visible notices**: surfaces actionable update / restart-required notices
//!   through MCP (`initialize` instructions + one-shot tool reply), `cua-hub doctor`,
//!   and the Windows system tray tooltip — never silently buried in `stderr` alone.

use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPO_WEB_BASE: &str = "https://github.com/jsshwqz/cua-hub";
const REPO_API_BASE: &str = "https://api.github.com/repos/jsshwqz/cua-hub";
/// Default interval between successful background checks (1 hour).
const AUTO_CHECK_INTERVAL_SECS: u64 = 60 * 60;
/// Short retry backoff after a transient network/extract failure (15 minutes).
const AUTO_ERROR_RETRY_SECS: u64 = 15 * 60;
/// TTL for sharing the latest discovered tag across multiple Agent processes.
const SHARED_LATEST_CACHE_TTL_SECS: u64 = 15 * 60;
const AUTO_UPDATE_LOCK_STALE_SECS: u64 = 15 * 60;
/// Only sweep staged `.new.<pid>` files untouched for at least 24 hours so an
/// in-flight download/copy in another live process is never deleted.
const STALE_STAGED_MIN_AGE_SECS: u64 = 24 * 60 * 60;

const SKILL_MD_EMBEDDED: &str = include_str!("../../../skills/cua-hub/SKILL.md");

/// Structured update notice exposed to MCP clients, `cua-hub doctor`, and the tray tooltip.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateNotice {
    /// `"updated_pending_restart"` or `"update_available"`.
    pub status: String,
    pub current_version: String,
    pub target_version: String,
    pub executable: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Persisted per-executable update diagnostics stored inside `~/.cua-hub/update-state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExeUpdateState {
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub latest_tag: Option<String>,
    /// Version downloaded, SHA-256 verified, and swapped on disk for THIS executable.
    #[serde(default)]
    pub installed_tag: Option<String>,
    #[serde(default)]
    pub last_checked_at: u64,
    #[serde(default)]
    pub last_ok: bool,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// On-disk state shared across multiple `cua-hub` installations/Agents on the same host.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateStateFile {
    #[serde(default)]
    pub cached_latest_tag: Option<String>,
    #[serde(default)]
    pub cached_latest_at: u64,
    #[serde(default)]
    pub executables: BTreeMap<String, ExeUpdateState>,
}

#[derive(Default)]
struct LiveNoticeSlot {
    notice: Option<UpdateNotice>,
    announced_key: Option<String>,
}

static LIVE_NOTICE: OnceLock<Mutex<LiveNoticeSlot>> = OnceLock::new();

fn notice_slot() -> &'static Mutex<LiveNoticeSlot> {
    LIVE_NOTICE.get_or_init(|| Mutex::new(LiveNoticeSlot::default()))
}

fn notice_dedup_key(n: &UpdateNotice) -> String {
    format!("{}:{}", n.status, n.target_version)
}

fn publish_live_notice(notice: Option<UpdateNotice>) {
    let tray_badge = notice.as_ref().map(|n| {
        if n.status == "updated_pending_restart" {
            format!("已更新 {} 待重启", n.target_version)
        } else {
            format!("发现新版 {}", n.target_version)
        }
    });
    cua_io::ambient_hud::set_tray_update_notice(tray_badge);
    cua_io::supervise::sync_policy_settings();

    if let Ok(mut guard) = notice_slot().lock() {
        let same_as_announced =
            notice.as_ref().map(notice_dedup_key).as_deref() == guard.announced_key.as_deref();
        if !same_as_announced {
            guard.announced_key = None;
        }
        guard.notice = notice;
    }
}

/// Return the currently active update notice (if a newer version is available or
/// already installed on disk awaiting restart).
pub fn current_update_notice() -> Option<UpdateNotice> {
    notice_slot().lock().ok().and_then(|g| g.notice.clone())
}

/// Return the active update notice at most once per `(status, target_version)`
/// per server process, so MCP tool replies surface it cleanly without spamming.
pub fn take_pending_mcp_notice() -> Option<UpdateNotice> {
    let mut guard = notice_slot().lock().ok()?;
    let notice = guard.notice.clone()?;
    let key = notice_dedup_key(&notice);
    if guard.announced_key.as_deref() == Some(key.as_str()) {
        return None;
    }
    guard.announced_key = Some(key);
    Some(notice)
}

/// Load any persisted update notice for the currently running executable (e.g.
/// an update that already completed earlier while another instance ran), clearing
/// stale `installed_tag` once the binary has restarted into the new version.
pub fn init_notice_from_disk() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let current = env!("CARGO_PKG_VERSION");
    let state_path = update_state_path(&auto_update_dir());
    let mut file = load_state_file(&state_path);
    let key = canonical_exe_key(&exe);
    let mut changed = false;

    if let Some(entry) = file.executables.get_mut(&key) {
        if entry.current_version != current {
            entry.current_version = current.to_string();
            changed = true;
        }
        if let Some(ref installed) = entry.installed_tag {
            if !is_newer_version(current, installed) {
                entry.installed_tag = None;
                entry.last_error = None;
                changed = true;
            }
        }
        if let Some(ref latest) = entry.latest_tag {
            if !is_newer_version(current, latest) {
                entry.last_error = None;
            }
        }
        let notice = build_notice_from_entry(current, &key, entry);
        if changed {
            save_state_file(&state_path, &file);
        }
        publish_live_notice(notice);
    }
}

fn build_notice_from_entry(
    current: &str,
    exe_key: &str,
    entry: &ExeUpdateState,
) -> Option<UpdateNotice> {
    if let Some(ref installed) = entry.installed_tag {
        if is_newer_version(current, installed) {
            return Some(UpdateNotice {
                status: "updated_pending_restart".into(),
                current_version: format!("v{current}"),
                target_version: installed.clone(),
                executable: exe_key.to_string(),
                message: format!(
                    "cua-hub {installed} has been downloaded, SHA-256 verified, and installed at {exe_key} (currently running v{current}). Restart this MCP server/Agent to activate {installed}."
                ),
                last_error: None,
            });
        }
    }
    if let Some(ref latest) = entry.latest_tag {
        if is_newer_version(current, latest) {
            let err_suffix = entry
                .last_error
                .as_deref()
                .map(|e| format!(" (background auto-update error: {e})"))
                .unwrap_or_default();
            return Some(UpdateNotice {
                status: "update_available".into(),
                current_version: format!("v{current}"),
                target_version: latest.clone(),
                executable: exe_key.to_string(),
                message: format!(
                    "Newer cua-hub {latest} is available (running v{current} at {exe_key}). Run `cua-hub update` to upgrade{err_suffix}."
                ),
                last_error: entry.last_error.clone(),
            });
        }
    }
    None
}

/// Format a concise diagnostic line for `cua-hub doctor`.
pub fn doctor_summary() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cua-hub"));
    let key = canonical_exe_key(&exe);
    let current = env!("CARGO_PKG_VERSION");
    let state_path = update_state_path(&auto_update_dir());
    let file = load_state_file(&state_path);
    let enabled = auto_update_enabled();
    let Some(entry) = file.executables.get(&key) else {
        return format!(
            "auto_update={} (no check recorded yet for {}; run `cua-hub update --check`)",
            if enabled { "on" } else { "off" },
            key
        );
    };
    if let Some(notice) = build_notice_from_entry(current, &key, entry) {
        return format!(
            "auto_update={} status={} current={} target={} last_checked_unix={} {}",
            if enabled { "on" } else { "off" },
            notice.status,
            notice.current_version,
            notice.target_version,
            entry.last_checked_at,
            notice
                .last_error
                .as_deref()
                .map(|e| format!("last_error={e}"))
                .unwrap_or_else(|| "ready".into())
        );
    }
    if !entry.last_ok {
        return format!(
            "auto_update={} last_check=FAILED at unix={} error={}",
            if enabled { "on" } else { "off" },
            entry.last_checked_at,
            entry.last_error.as_deref().unwrap_or("unknown")
        );
    }
    format!(
        "auto_update={} up_to_date (latest={}, last_checked_unix={})",
        if enabled { "on" } else { "off" },
        entry.latest_tag.as_deref().unwrap_or(current),
        entry.last_checked_at
    )
}

/// Parse numeric `major.minor.patch` tuple (ignoring optional leading `v` or `-prerelease`).
fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches('v').split('-').next()?;
    let mut parts = clean.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Return `true` when `latest` is strictly newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => current.trim().trim_start_matches('v') != latest.trim().trim_start_matches('v'),
    }
}

/// Extract release tag (e.g. `v0.3.7`) from GitHub's `/releases/latest` `Location` redirect URL.
pub fn parse_tag_from_redirect_location(location: &str) -> Option<String> {
    let without_query = location
        .split(['?', '#'])
        .next()?
        .trim()
        .trim_end_matches('/');
    let (_, tag) = without_query.rsplit_once("/releases/tag/")?;
    let tag = tag.trim();
    if tag.is_empty() || tag.contains('/') || parse_semver(tag).is_none() {
        return None;
    }
    Some(tag.to_string())
}

/// Map `(os, arch, version)` to the canonical GitHub Release asset archive filename.
pub fn platform_asset_name(os: &str, arch: &str, version: &str) -> Result<String> {
    let ver = version.trim().trim_start_matches('v');
    match (os, arch) {
        ("windows", "x86_64") => Ok(format!("cua-hub-windows-x64-{ver}.zip")),
        ("linux", "x86_64") => Ok(format!("cua-hub-linux-x64-{ver}.tar.gz")),
        ("macos", "aarch64") => Ok(format!("cua-hub-macos-arm64-{ver}.tar.gz")),
        ("macos", "x86_64") => Ok(format!("cua-hub-macos-x64-{ver}.tar.gz")),
        _ => bail!("unsupported self-update platform: {os}/{arch}"),
    }
}

/// Parse `SHA256SUMS.txt` lines (`<64-hex>  <filename>`).
pub fn parse_sha256sums(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(file) = parts.next() else {
            continue;
        };
        let name = file
            .trim_start_matches('*')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file);
        map.insert(name.to_string(), hash.to_ascii_lowercase());
    }
    map
}

/// Verify downloaded archive bytes against `SHA256SUMS.txt`.
pub fn verify_archive_sha256(bytes: &[u8], filename: &str, manifest: &str) -> Result<()> {
    let sums = parse_sha256sums(manifest);
    let expected = sums
        .get(filename)
        .ok_or_else(|| anyhow::anyhow!("`{filename}` missing from SHA256SUMS.txt"))?;
    let actual = cua_core::security::sha256_hex(bytes);
    if &actual != expected {
        bail!("SHA-256 mismatch for `{filename}`: expected {expected}, got {actual}");
    }
    Ok(())
}

/// Best-effort cleanup of unlocked stale `cua-hub.exe.old*` backups left by prior hot-swaps.
fn sweep_stale_old_backups(current_exe: &Path) {
    let Some(parent) = current_exe.parent() else {
        return;
    };
    let Some(base) = current_exe.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let prefix = format!("{base}.old");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str() {
            if s == prefix || s.starts_with(&format!("{prefix}.")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Pure predicate: staged temp files look like `.{exe_base}.new.<pid>` and are
/// only stale once their mtime is >= [`STALE_STAGED_MIN_AGE_SECS`] old.
fn is_stale_staged_name(name: &str, exe_base: &str, modified: SystemTime, now: SystemTime) -> bool {
    let prefix = format!(".{exe_base}.new.");
    let Some(suffix) = name.strip_prefix(&prefix) else {
        return false;
    };
    if suffix.is_empty() {
        return false;
    }
    now.duration_since(modified)
        .map(|age| age.as_secs() >= STALE_STAGED_MIN_AGE_SECS)
        .unwrap_or(false)
}

/// Remove stale `.new.<pid>` files inside `dir` older than 24h. Returns count removed.
fn sweep_staged_files_in(dir: &Path, exe_base: &str, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(&format!(".{exe_base}.new.")) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|modified| is_stale_staged_name(name_str, exe_base, modified, now))
            .unwrap_or(false);
        if stale && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn sweep_stale_staged_backups(current_exe: &Path) {
    let Some(parent) = current_exe.parent() else {
        return;
    };
    let Some(base) = current_exe.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let _ = sweep_staged_files_in(parent, base, SystemTime::now());
}

fn sweep_stale_backups(current_exe: &Path) {
    sweep_stale_old_backups(current_exe);
    sweep_stale_staged_backups(current_exe);
}

/// Replace `current_exe` safely with `new_bin` (renaming active `.exe` to a unique
/// `.old.<pid>` backup on Windows so consecutive updates never collide on a locked `.old`).
pub fn replace_executable_safely(current_exe: &Path, new_bin: &Path) -> Result<()> {
    if !new_bin.exists() {
        bail!("extracted binary not found at {}", new_bin.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(new_bin)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(new_bin, perms)?;
    }

    sweep_stale_backups(current_exe);

    let parent = current_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let exe_name = current_exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("cua-hub");
    let staged = parent.join(format!(".{exe_name}.new.{}", std::process::id()));
    std::fs::copy(new_bin, &staged)?;

    if std::fs::rename(&staged, current_exe).is_ok() {
        return Ok(());
    }

    // Windows locks a running `.exe` against direct overwrite, but allows renaming it in place.
    // Use a unique PID + nanos suffix so consecutive updates never collide with an older locked `.old`.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let backup =
        current_exe.with_file_name(format!("{exe_name}.old.{}.{nonce}", std::process::id()));
    let _ = std::fs::remove_file(&backup);
    if let Err(e) = std::fs::rename(current_exe, &backup) {
        let _ = std::fs::remove_file(&staged);
        return Err(e).with_context(|| format!("rename running binary to {}", backup.display()));
    }
    if let Err(e) = std::fs::rename(&staged, current_exe) {
        let _ = std::fs::rename(&backup, current_exe);
        let _ = std::fs::remove_file(&staged);
        return Err(e.into());
    }
    Ok(())
}

/// Execute an archive extraction command with detached `stdin`/`stdout` (never
/// leaking bytes into stdio MCP JSON-RPC streams) and `CREATE_NO_WINDOW` on
/// Windows so background auto-updates never flash a console window.
fn run_extract_cmd(cmd: &mut std::process::Command, label: &str) -> Result<()> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .with_context(|| format!("invoke {label} to extract release archive"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let snippet: String = stderr.trim().chars().take(240).collect();
    if snippet.is_empty() {
        bail!("{label} exited with status {}", output.status);
    }
    bail!("{label} failed ({}): {snippet}", output.status);
}

/// Extract `.tar.gz` or `.zip` archive reliably across Linux, macOS, and Windows
/// (avoiding Git Bash GNU `tar` failure on `.zip` by preferring `%SystemRoot%\System32\tar.exe`
/// and falling back to PowerShell `Expand-Archive`, never writing to inherited stdout).
fn extract_archive(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    let is_zip = archive_path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));

    #[cfg(windows)]
    if is_zip {
        let mut tar_err: Option<anyhow::Error> = None;
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let sys_tar = PathBuf::from(&system_root).join("System32").join("tar.exe");
        if sys_tar.exists() {
            let mut cmd = std::process::Command::new(&sys_tar);
            cmd.arg("-xf").arg(archive_path).arg("-C").arg(extract_dir);
            match run_extract_cmd(&mut cmd, "System32 tar.exe") {
                Ok(()) => return Ok(()),
                Err(e) => tar_err = Some(e),
            }
        }
        let escaped_archive = archive_path.to_string_lossy().replace('\'', "''");
        let escaped_dest = extract_dir.to_string_lossy().replace('\'', "''");
        let mut ps = std::process::Command::new("powershell.exe");
        ps.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Expand-Archive -LiteralPath '{escaped_archive}' -DestinationPath '{escaped_dest}' -Force"
            ),
        ]);
        if let Err(ps_err) = run_extract_cmd(&mut ps, "PowerShell Expand-Archive") {
            match tar_err {
                Some(te) => bail!(
                    "failed to extract `{}`: {te}; fallback failed: {ps_err}",
                    archive_path.display()
                ),
                None => bail!("failed to extract `{}`: {ps_err}", archive_path.display()),
            }
        }
        return Ok(());
    }

    let mut cmd = std::process::Command::new("tar");
    if is_zip {
        cmd.arg("-xf");
    } else {
        cmd.arg("-xzf");
    }
    cmd.arg(archive_path).arg("-C").arg(extract_dir);
    run_extract_cmd(&mut cmd, "tar")
        .with_context(|| format!("failed to extract `{}`", archive_path.display()))
}

/// Sync `SKILL.md` across existing installed Agent skill directories under `home`
/// (and install into `.gemini/config/skills/cua-hub/SKILL.md` when `install_default` is true).
pub fn sync_installed_skills(
    skill_md: &[u8],
    home: &Path,
    install_default: bool,
) -> Result<Vec<PathBuf>> {
    let candidates = [
        home.join(".gemini/config/skills/cua-hub"),
        home.join(".claude/skills/cua-hub"),
        home.join(".codex/skills/cua-hub"),
        home.join(".agents/skills/cua-hub"),
        home.join(".cursor/skills/cua-hub"),
    ];
    let mut updated = Vec::new();
    for (idx, dir) in candidates.iter().enumerate() {
        let exists = dir.exists();
        if exists || (install_default && idx == 0) {
            std::fs::create_dir_all(dir)?;
            let target = dir.join("SKILL.md");
            std::fs::write(&target, skill_md)?;
            updated.push(target);
        }
    }
    Ok(updated)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn canonical_exe_key(exe: &Path) -> String {
    std::fs::canonicalize(exe)
        .unwrap_or_else(|_| exe.to_path_buf())
        .to_string_lossy()
        .to_string()
}

fn github_http_client(no_redirect: bool, no_proxy: bool) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("cua-hub/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(if no_redirect { 20 } else { 120 }));
    if no_redirect {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    if no_proxy {
        builder = builder.no_proxy();
    }
    builder.build().context("build GitHub HTTP client")
}

fn env_https_proxy() -> Option<String> {
    ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
}

/// Only loopback proxies (127.0.0.0/8, localhost, [::1]) qualify for direct
/// fallback when they refuse connections (e.g. closed Clash/v2ray on :7890).
/// Remote or corporate proxy servers are network policy boundaries and are
/// never bypassed automatically.
fn is_loopback_proxy_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let Ok(url) = reqwest::Url::parse(&candidate) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare == "::1" {
        return true;
    }
    bare.parse::<std::net::Ipv4Addr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Send a GET via `primary`. Only when the failure is a connection error AND the
/// configured proxy points to loopback do we retry once via `direct` (`.no_proxy()`).
async fn send_get_with_fallback(
    primary: &reqwest::Client,
    direct: &reqwest::Client,
    proxy_env: Option<&str>,
    build_req: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
) -> Result<reqwest::Response> {
    match build_req(primary).send().await {
        Ok(resp) => Ok(resp),
        Err(err) if err.is_connect() && proxy_env.map(is_loopback_proxy_url).unwrap_or(false) => {
            build_req(direct)
                .send()
                .await
                .context("retry GitHub request directly after loopback proxy connect failure")
        }
        Err(err) => Err(err).context("send GitHub HTTP request"),
    }
}

async fn github_get_with_env_fallback(
    no_redirect: bool,
    build_req: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
) -> Result<reqwest::Response> {
    let primary = github_http_client(no_redirect, false)?;
    let direct = github_http_client(no_redirect, true)?;
    let proxy_env = env_https_proxy();
    send_get_with_fallback(&primary, &direct, proxy_env.as_deref(), build_req).await
}

fn github_token_from_env() -> Option<String> {
    std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Discover latest GitHub Release tag without hitting `api.github.com`'s 60 req/hr rate limit
/// (uses `GET https://github.com/jsshwqz/cua-hub/releases/latest` 302 `Location` first, then
/// falls back to the REST API if needed).
async fn discover_latest_tag() -> Result<String> {
    let probe_url = format!("{REPO_WEB_BASE}/releases/latest");
    if let Ok(resp) = github_get_with_env_fallback(true, |client| client.get(&probe_url)).await {
        if let Some(loc) = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
        {
            if let Some(tag) = parse_tag_from_redirect_location(loc) {
                return Ok(tag);
            }
        }
    }

    // Fallback: GitHub REST API (with optional token to avoid anonymous rate limits).
    let api_url = format!("{REPO_API_BASE}/releases/latest");
    let token = github_token_from_env();
    let release = github_get_with_env_fallback(false, |client| {
        let mut req = client
            .get(&api_url)
            .header("Accept", "application/vnd.github+json");
        if let Some(tok) = token.as_deref() {
            req = req.bearer_auth(tok);
        }
        req
    })
    .await
    .with_context(|| format!("fetch GitHub release from {api_url}"))?
    .error_for_status()
    .with_context(|| format!("GitHub release request failed for {api_url}"))?
    .json::<Value>()
    .await
    .context("decode GitHub release response")?;
    release["tag_name"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing tag_name in release payload"))
}

fn normalize_tag(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.starts_with('v') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

struct InstalledRelease {
    executable: PathBuf,
    synced_skills: Vec<PathBuf>,
}

async fn install_release_by_tag(
    tag: &str,
    install_skill: bool,
    verbose: bool,
) -> Result<InstalledRelease> {
    let asset_name = platform_asset_name(std::env::consts::OS, std::env::consts::ARCH, tag)?;
    let base_url = std::env::var("CUA_HUB_RELEASE_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{REPO_WEB_BASE}/releases/download/{tag}"));

    let asset_url = format!("{base_url}/{asset_name}");
    let sums_url = format!("{base_url}/SHA256SUMS.txt");

    if verbose {
        eprintln!("downloading {asset_name} from {asset_url}...");
    }
    let archive_bytes = github_get_with_env_fallback(false, |client| client.get(&asset_url))
        .await
        .with_context(|| format!("download {asset_url}"))?
        .error_for_status()
        .with_context(|| format!("download failed for {asset_url}"))?
        .bytes()
        .await?;

    let manifest = github_get_with_env_fallback(false, |client| client.get(&sums_url))
        .await
        .with_context(|| format!("download {sums_url}"))?
        .error_for_status()
        .with_context(|| format!("SHA256SUMS.txt missing or unreachable at {sums_url}"))?
        .text()
        .await?;
    verify_archive_sha256(&archive_bytes, &asset_name, &manifest)?;
    if verbose {
        eprintln!("sha256 verified OK");
    }

    let tmp_dir = std::env::temp_dir().join(format!(
        "cua-hub-update-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir)?;
    let archive_path = tmp_dir.join(&asset_name);
    std::fs::write(&archive_path, &archive_bytes)?;

    let extract_dir = tmp_dir.join("out");
    std::fs::create_dir_all(&extract_dir)?;
    if let Err(err) = extract_archive(&archive_path, &extract_dir) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err);
    }

    let bin_name = if cfg!(windows) {
        "cua-hub.exe"
    } else {
        "cua-hub"
    };
    let extracted_bin = extract_dir.join(bin_name);
    let current_exe = std::env::current_exe()?;
    if let Err(error) = replace_executable_safely(&current_exe, &extracted_bin) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(error);
    }

    let skill_bytes = std::fs::read(extract_dir.join("SKILL.md"))
        .unwrap_or_else(|_| SKILL_MD_EMBEDDED.as_bytes().to_vec());
    let synced_skills = sync_installed_skills(&skill_bytes, &home_dir(), install_skill)?;
    let _ = std::fs::remove_dir_all(&tmp_dir);

    Ok(InstalledRelease {
        executable: current_exe,
        synced_skills,
    })
}

/// Structured outcome returned by [`run_update_structured`] for both CLI and MCP callers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// `"up_to_date"`, `"update_available"`, `"updated_pending_restart"`.
    pub status: String,
    pub binary: String,
    pub current_version: String,
    pub latest_tag: String,
    pub update_available: bool,
    pub restart_required: bool,
    pub sha256_verified: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub synced_skills: Vec<String>,
    pub message: String,
}

/// Perform a manual check (`check_only = true`) or check + SHA-256-verified hot-swap
/// (`check_only = false`) without writing to stdout (safe for stdio MCP tool handlers).
pub async fn run_update_structured(
    check_only: bool,
    target_version: Option<String>,
    install_skill: bool,
) -> Result<UpdateOutcome> {
    if let Ok(exe) = std::env::current_exe() {
        sweep_stale_backups(&exe);
    }
    let tag = match target_version.as_deref() {
        Some(v) => normalize_tag(v),
        None => discover_latest_tag().await?,
    };
    let current = env!("CARGO_PKG_VERSION");
    let newer = is_newer_version(current, &tag);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cua-hub"));
    let exe_key = canonical_exe_key(&exe);
    let state_path = update_state_path(&auto_update_dir());
    let now = now_unix_secs();

    let prev = load_state_file(&state_path);
    let already_installed_pending_restart = newer
        && prev
            .executables
            .get(&exe_key)
            .and_then(|e| e.installed_tag.as_deref())
            == Some(tag.as_str());

    if check_only {
        let mut file = prev;
        file.cached_latest_tag = Some(tag.clone());
        file.cached_latest_at = now;
        let entry = file.executables.entry(exe_key.clone()).or_default();
        entry.current_version = current.to_string();
        entry.latest_tag = Some(tag.clone());
        entry.last_checked_at = now;
        entry.last_ok = true;
        entry.last_error = None;
        let notice = build_notice_from_entry(current, &exe_key, entry);
        save_state_file(&state_path, &file);
        publish_live_notice(notice);

        let (status, restart_required, message) = if already_installed_pending_restart {
            (
                "updated_pending_restart",
                true,
                format!(
                    "cua-hub {tag} is already downloaded and installed at {exe_key} (running v{current}). Restart this Agent/MCP server to activate {tag}."
                ),
            )
        } else if newer {
            (
                "update_available",
                false,
                format!(
                    "Newer cua-hub {tag} is available (running v{current} at {exe_key}). Call `skill(action=\"update\")` or run `cua-hub update` to install it."
                ),
            )
        } else {
            (
                "up_to_date",
                false,
                format!("cua-hub is up to date at v{current} (latest {tag})."),
            )
        };
        return Ok(UpdateOutcome {
            status: status.into(),
            binary: exe_key,
            current_version: format!("v{current}"),
            latest_tag: tag,
            update_available: newer,
            restart_required,
            sha256_verified: already_installed_pending_restart,
            synced_skills: Vec::new(),
            message,
        });
    }

    if !newer && target_version.is_none() {
        let synced =
            sync_installed_skills(SKILL_MD_EMBEDDED.as_bytes(), &home_dir(), install_skill)?;
        let mut file = prev;
        file.cached_latest_tag = Some(tag.clone());
        file.cached_latest_at = now;
        let entry = file.executables.entry(exe_key.clone()).or_default();
        entry.current_version = current.to_string();
        entry.latest_tag = Some(tag.clone());
        entry.installed_tag = None;
        entry.last_checked_at = now;
        entry.last_ok = true;
        entry.last_error = None;
        save_state_file(&state_path, &file);
        publish_live_notice(None);

        let synced_str: Vec<String> = synced.iter().map(|p| p.display().to_string()).collect();
        return Ok(UpdateOutcome {
            status: "up_to_date".into(),
            binary: exe_key,
            current_version: format!("v{current}"),
            latest_tag: tag,
            update_available: false,
            restart_required: false,
            sha256_verified: false,
            message: format!(
                "cua-hub is already up to date at v{current} (synced {} skill file(s)).",
                synced_str.len()
            ),
            synced_skills: synced_str,
        });
    }

    if already_installed_pending_restart {
        let synced =
            sync_installed_skills(SKILL_MD_EMBEDDED.as_bytes(), &home_dir(), install_skill)?;
        let synced_str: Vec<String> = synced.iter().map(|p| p.display().to_string()).collect();
        let notice = prev
            .executables
            .get(&exe_key)
            .and_then(|entry| build_notice_from_entry(current, &exe_key, entry));
        publish_live_notice(notice);
        return Ok(UpdateOutcome {
            status: "updated_pending_restart".into(),
            binary: exe_key.clone(),
            current_version: format!("v{current}"),
            latest_tag: tag.clone(),
            update_available: true,
            restart_required: true,
            sha256_verified: true,
            synced_skills: synced_str,
            message: format!(
                "cua-hub {tag} is already downloaded, SHA-256 verified, and installed at {exe_key}. Restart this Agent/MCP server to activate {tag}."
            ),
        });
    }

    let Some(_lock) = AutoUpdateLock::try_acquire(&auto_update_dir(), &exe_key) else {
        bail!("another update is already in progress for {exe_key}; retry shortly");
    };

    let installed = match install_release_by_tag(&tag, install_skill, false).await {
        Ok(res) => res,
        Err(error) => {
            let mut file = load_state_file(&state_path);
            file.cached_latest_tag = Some(tag.clone());
            file.cached_latest_at = now;
            let entry = file.executables.entry(exe_key.clone()).or_default();
            entry.current_version = current.to_string();
            entry.latest_tag = Some(tag.clone());
            entry.last_checked_at = now;
            entry.last_ok = false;
            entry.last_error = Some(error.to_string());
            let notice = build_notice_from_entry(current, &exe_key, entry);
            save_state_file(&state_path, &file);
            publish_live_notice(notice);
            return Err(error);
        }
    };

    let mut file = load_state_file(&state_path);
    file.cached_latest_tag = Some(tag.clone());
    file.cached_latest_at = now;
    let entry = file.executables.entry(exe_key.clone()).or_default();
    entry.current_version = current.to_string();
    entry.latest_tag = Some(tag.clone());
    entry.installed_tag = Some(tag.clone());
    entry.last_checked_at = now;
    entry.last_ok = true;
    entry.last_error = None;
    let notice = build_notice_from_entry(current, &exe_key, entry);
    save_state_file(&state_path, &file);
    publish_live_notice(notice);

    let synced_str: Vec<String> = installed
        .synced_skills
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    Ok(UpdateOutcome {
        status: "updated_pending_restart".into(),
        binary: installed.executable.display().to_string(),
        current_version: format!("v{current}"),
        latest_tag: tag.clone(),
        update_available: true,
        restart_required: true,
        sha256_verified: true,
        message: format!(
            "Updated cua-hub from v{current} to {tag} (SHA-256 verified) at {}. Synced {} skill file(s). Restart this Agent/MCP server to activate {tag}.",
            installed.executable.display(),
            synced_str.len()
        ),
        synced_skills: synced_str,
    })
}

pub async fn run_update(
    check_only: bool,
    target_version: Option<String>,
    install_skill: bool,
) -> Result<()> {
    let outcome = run_update_structured(check_only, target_version, install_skill).await?;
    println!("binary:  {}", outcome.binary);
    println!("current: {}", outcome.current_version);
    println!("latest:  {}", outcome.latest_tag);
    match outcome.status.as_str() {
        "up_to_date" => {
            if check_only {
                println!("up to date");
            } else {
                println!(
                    "already up to date (synced {} skill file(s))",
                    outcome.synced_skills.len()
                );
            }
        }
        "update_available" => {
            println!("update available: run `cua-hub update` to upgrade");
        }
        "updated_pending_restart" => {
            if outcome.sha256_verified {
                println!("sha256 verified OK");
            }
            println!("updated binary: {}", outcome.binary);
            for path in &outcome.synced_skills {
                println!("synced skill:   {path}");
            }
            println!(
                "restart any running MCP server/Agent to activate {}",
                outcome.latest_tag
            );
        }
        _ => println!("{}", outcome.message),
    }
    Ok(())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn env_flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

fn auto_update_enabled() -> bool {
    env_flag("CUA_HUB_AUTO_UPDATE", true)
}

fn auto_update_interval_secs() -> u64 {
    std::env::var("CUA_HUB_UPDATE_CHECK_INTERVAL_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(AUTO_CHECK_INTERVAL_SECS)
}

fn auto_update_dir() -> PathBuf {
    home_dir().join(".cua-hub")
}

fn update_state_path(dir: &Path) -> PathBuf {
    dir.join("update-state.json")
}

fn load_state_file(path: &Path) -> UpdateStateFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<UpdateStateFile>(&raw).ok())
        .unwrap_or_default()
}

fn save_state_file(path: &Path, state: &UpdateStateFile) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::copy(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Decide whether THIS executable should run an update check now, respecting
/// per-executable cooldowns (short 15m retry on failure; configurable 1h on success)
/// and immediately triggering if another Agent already discovered a newer tag in
/// `cached_latest_tag` that THIS executable has not installed yet.
fn should_check_for_exe(
    state: &UpdateStateFile,
    exe_key: &str,
    current_version: &str,
    now: u64,
    interval_secs: u64,
) -> bool {
    if interval_secs == 0 {
        return true;
    }
    let Some(entry) = state.executables.get(exe_key) else {
        return true;
    };
    // If another Agent on this machine already saw a newer release tag that THIS
    // executable has not installed yet, act promptly instead of waiting for cooldown.
    if let Some(ref cached_tag) = state.cached_latest_tag {
        let cache_fresh = now >= state.cached_latest_at
            && now.saturating_sub(state.cached_latest_at) < SHARED_LATEST_CACHE_TTL_SECS;
        if cache_fresh
            && is_newer_version(current_version, cached_tag)
            && entry.installed_tag.as_deref() != Some(cached_tag.as_str())
            && (entry.last_ok
                || now.saturating_sub(entry.last_checked_at)
                    >= AUTO_ERROR_RETRY_SECS.min(interval_secs))
        {
            return true;
        }
    }
    let required_wait = if entry.last_ok {
        interval_secs
    } else {
        AUTO_ERROR_RETRY_SECS.min(interval_secs)
    };
    now < entry.last_checked_at || now.saturating_sub(entry.last_checked_at) >= required_wait
}

fn fresh_cached_latest_tag(state: &UpdateStateFile, now: u64) -> Option<String> {
    let tag = state.cached_latest_tag.as_ref()?;
    if now >= state.cached_latest_at
        && now.saturating_sub(state.cached_latest_at) < SHARED_LATEST_CACHE_TTL_SECS
    {
        Some(tag.clone())
    } else {
        None
    }
}

fn exe_lock_filename(exe_key: &str) -> String {
    let hash = cua_core::security::sha256_hex(exe_key.as_bytes());
    format!("auto-update-{}.lock", &hash[..12.min(hash.len())])
}

struct AutoUpdateLock {
    path: PathBuf,
}

impl AutoUpdateLock {
    fn try_acquire(dir: &Path, exe_key: &str) -> Option<Self> {
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join(exe_lock_filename(exe_key));
        for _ in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let _ = write!(file, "{}", std::process::id());
                    return Some(Self { path });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .map(|age| age.as_secs() >= AUTO_UPDATE_LOCK_STALE_SECS)
                        .unwrap_or(false);
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    return None;
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for AutoUpdateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Background GitHub Releases updater used by long-running `serve` / `console`
/// processes. Never writes to stdout (stdio MCP owns that channel), never blocks
/// command startup, and publishes live MCP + tray notices when an update is found
/// or installed on disk.
async fn auto_update_once() -> Result<()> {
    init_notice_from_disk();
    // Sweep stale `.old*` and aged `.new.*` leftovers on every worker tick, even
    // when auto-update is disabled or GitHub fetch later fails.
    if let Ok(exe) = std::env::current_exe() {
        sweep_stale_backups(&exe);
    }
    if !auto_update_enabled() {
        return Ok(());
    }

    let exe = std::env::current_exe().context("resolve current executable path")?;
    let exe_key = canonical_exe_key(&exe);
    let current = env!("CARGO_PKG_VERSION");
    let dir = auto_update_dir();
    let state_path = update_state_path(&dir);
    let now = now_unix_secs();
    let state_before = load_state_file(&state_path);

    if !should_check_for_exe(
        &state_before,
        &exe_key,
        current,
        now,
        auto_update_interval_secs(),
    ) {
        return Ok(());
    }

    let Some(_lock) = AutoUpdateLock::try_acquire(&dir, &exe_key) else {
        return Ok(());
    };

    let tag = match fresh_cached_latest_tag(&state_before, now) {
        Some(cached) => cached,
        None => match discover_latest_tag().await {
            Ok(t) => t,
            Err(err) => {
                let mut file = load_state_file(&state_path);
                let entry = file.executables.entry(exe_key.clone()).or_default();
                entry.current_version = current.to_string();
                entry.last_checked_at = now;
                entry.last_ok = false;
                entry.last_error = Some(err.to_string());
                let notice = build_notice_from_entry(current, &exe_key, entry);
                save_state_file(&state_path, &file);
                publish_live_notice(notice);
                return Err(err.context("check latest cua-hub release"));
            }
        },
    };

    if !is_newer_version(current, &tag) {
        let mut file = load_state_file(&state_path);
        file.cached_latest_tag = Some(tag.clone());
        file.cached_latest_at = now;
        let entry = file.executables.entry(exe_key).or_default();
        entry.current_version = current.to_string();
        entry.latest_tag = Some(tag.clone());
        entry.installed_tag = None;
        entry.last_checked_at = now;
        entry.last_ok = true;
        entry.last_error = None;
        save_state_file(&state_path, &file);
        publish_live_notice(None);
        tracing::debug!(current, tag, "cua-hub is up to date");
        return Ok(());
    }

    // Already hot-swapped THIS exact executable onto disk earlier while this process kept running.
    if state_before
        .executables
        .get(&exe_key)
        .and_then(|e| e.installed_tag.as_deref())
        == Some(tag.as_str())
    {
        let mut file = load_state_file(&state_path);
        file.cached_latest_tag = Some(tag.clone());
        file.cached_latest_at = now;
        let entry = file.executables.entry(exe_key.clone()).or_default();
        entry.current_version = current.to_string();
        entry.latest_tag = Some(tag.clone());
        entry.installed_tag = Some(tag);
        entry.last_checked_at = now;
        entry.last_ok = true;
        entry.last_error = None;
        let notice = build_notice_from_entry(current, &exe_key, entry);
        save_state_file(&state_path, &file);
        publish_live_notice(notice);
        return Ok(());
    }

    eprintln!(
        "[cua-hub] new GitHub Release {tag} available (current v{current} at {exe_key}); updating in background..."
    );
    match install_release_by_tag(&tag, false, false).await {
        Ok(installed) => {
            let mut file = load_state_file(&state_path);
            file.cached_latest_tag = Some(tag.clone());
            file.cached_latest_at = now;
            let entry = file.executables.entry(exe_key.clone()).or_default();
            entry.current_version = current.to_string();
            entry.latest_tag = Some(tag.clone());
            entry.installed_tag = Some(tag.clone());
            entry.last_checked_at = now;
            entry.last_ok = true;
            entry.last_error = None;
            let notice = build_notice_from_entry(current, &exe_key, entry);
            save_state_file(&state_path, &file);
            publish_live_notice(notice);
            eprintln!(
                "[cua-hub] updated to {tag} at {}. Restart cua-hub to activate the new version.",
                installed.executable.display()
            );
            if !installed.synced_skills.is_empty() {
                tracing::debug!(
                    count = installed.synced_skills.len(),
                    "synced installed cua-hub skill files during automatic update"
                );
            }
            Ok(())
        }
        Err(error) => {
            let mut file = load_state_file(&state_path);
            file.cached_latest_tag = Some(tag.clone());
            file.cached_latest_at = now;
            let entry = file.executables.entry(exe_key.clone()).or_default();
            entry.current_version = current.to_string();
            entry.latest_tag = Some(tag.clone());
            entry.last_checked_at = now;
            entry.last_ok = false;
            entry.last_error = Some(error.to_string());
            let notice = build_notice_from_entry(current, &exe_key, entry);
            save_state_file(&state_path, &file);
            publish_live_notice(notice);
            Err(error.context(format!(
                "automatic update to {tag} failed; continuing with v{current}"
            )))
        }
    }
}

/// Long-lived background worker for `cua-hub serve` / `cua-hub console`.
pub async fn watch_for_updates() {
    init_notice_from_disk();
    loop {
        if let Err(error) = auto_update_once().await {
            tracing::warn!(error = %error, "automatic update from GitHub Releases failed");
        }
        if !auto_update_enabled() {
            return;
        }
        let configured = auto_update_interval_secs();
        let wait_secs = if configured == 0 {
            AUTO_CHECK_INTERVAL_SECS
        } else {
            configured.max(60)
        };
        tokio::time::sleep(Duration::from_secs(wait_secs)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_proxy_detection_only_matches_local_addresses() {
        for ok in [
            "http://127.0.0.1:7890",
            "127.0.0.1:7890",
            "http://localhost:10810",
            "socks5://127.0.0.1:10808",
            "http://[::1]:7890",
            "http://127.0.0.2:8080",
        ] {
            assert!(is_loopback_proxy_url(ok), "expected loopback: {ok}");
        }
        for not_local in [
            "",
            "http://192.168.1.5:7890",
            "http://10.0.0.8:7890",
            "http://proxy.corp.example:8080",
            "not a url",
        ] {
            assert!(
                !is_loopback_proxy_url(not_local),
                "must not treat as loopback: {not_local}"
            );
        }
    }

    #[test]
    fn stale_staged_sweep_removes_only_old_new_files() {
        let dir = std::env::temp_dir().join(format!(
            "cua-staged-sweep-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let old_time = now - Duration::from_secs(STALE_STAGED_MIN_AGE_SECS + 3600);
        let fresh_time = now - Duration::from_secs(60);

        let stale_path = dir.join(".cua-hub.exe.new.111");
        let fresh_path = dir.join(".cua-hub.exe.new.222");
        let future_path = dir.join(".cua-hub.exe.new.333");
        let old_backup = dir.join("cua-hub.exe.old.444");
        for p in [&stale_path, &fresh_path, &future_path, &old_backup] {
            std::fs::write(p, b"exe").unwrap();
        }
        // Open with write access: Windows SetFileTime requires FILE_WRITE_ATTRIBUTES
        // (File::open is read-only and fails with AccessDenied on Windows). Drop each
        // handle before sweeping so deletion never races an open handle.
        for (path, mtime) in [
            (&stale_path, old_time),
            (&fresh_path, fresh_time),
            (&future_path, now + Duration::from_secs(3600)),
        ] {
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(mtime).unwrap();
            drop(file);
        }

        let removed = sweep_staged_files_in(&dir, "cua-hub.exe", now);
        assert_eq!(removed, 1);
        assert!(!stale_path.exists(), "24h-old staged temp must be removed");
        assert!(
            fresh_path.exists(),
            "fresh in-flight staged file must survive"
        );
        assert!(
            future_path.exists(),
            "future-mtime staged file must survive"
        );
        assert!(
            old_backup.exists(),
            ".old backups handled by existing sweep"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dead_loopback_proxy_falls_back_but_remote_proxy_never_bypassed() {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        // Counting local HTTP server on 127.0.0.1:0 (handles multiple connections).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server_port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let stop_t = Arc::clone(&stop);
        let hits_t = Arc::clone(&hits);
        let server = std::thread::spawn(move || {
            while !stop_t.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        hits_t.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        let body = b"ok";
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                        let _ = stream.flush();
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // Reserve then drop a local port so nothing listens there (10061 refused).
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = closed.local_addr().unwrap().port();
        drop(closed);
        let dead_proxy = format!("http://127.0.0.1:{dead_port}");
        let target_url = format!("http://127.0.0.1:{server_port}/ping");

        // Explicit proxy with `no_proxy(None)` so ambient NO_PROXY cannot make
        // `primary` bypass the dead proxy and cause a false-positive pass.
        let proxy = reqwest::Proxy::all(&dead_proxy).unwrap().no_proxy(None);
        let primary = reqwest::Client::builder()
            .proxy(proxy)
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let direct = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        // 1. Prove `primary` itself really fails through the dead proxy and the
        // local HTTP server receives zero requests from it.
        let primary_alone = primary.get(&target_url).send().await;
        assert!(
            primary_alone
                .as_ref()
                .err()
                .map(|e| e.is_connect())
                .unwrap_or(false),
            "primary must fail with connect error via dead proxy: {:?}",
            primary_alone.map(|r| r.status())
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0, "server must not be hit yet");

        // 2. With loopback proxy env set, fallback reaches the server exactly once.
        let resp =
            send_get_with_fallback(&primary, &direct, Some(&dead_proxy), |c| c.get(&target_url))
                .await
                .expect("loopback dead proxy must fall back to direct connection");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "ok");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "server must be hit by fallback once"
        );

        // 3. Non-loopback proxy must never be bypassed: fails and hits nothing new.
        let remote_proxy_guard =
            send_get_with_fallback(&primary, &direct, Some("http://192.168.1.5:7890"), |c| {
                c.get(&target_url)
            })
            .await;
        assert!(
            remote_proxy_guard.is_err(),
            "non-loopback proxy must not be bypassed"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "remote proxy guard must not hit server"
        );

        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
    }

    #[test]
    fn semver_comparison_and_asset_names() {
        assert!(is_newer_version("0.2.0", "v0.2.1"));
        assert!(is_newer_version("0.2.1", "0.3.0"));
        assert!(is_newer_version("0.3.6", "v0.3.7"));
        assert!(!is_newer_version("0.3.7", "v0.3.7"));
        assert!(!is_newer_version("0.3.7", "v0.3.6"));

        assert_eq!(
            platform_asset_name("windows", "x86_64", "v0.3.7").unwrap(),
            "cua-hub-windows-x64-0.3.7.zip"
        );
        assert_eq!(
            platform_asset_name("linux", "x86_64", "0.3.7").unwrap(),
            "cua-hub-linux-x64-0.3.7.tar.gz"
        );
        assert_eq!(
            platform_asset_name("macos", "aarch64", "0.3.7").unwrap(),
            "cua-hub-macos-arm64-0.3.7.tar.gz"
        );
        assert_eq!(
            platform_asset_name("macos", "x86_64", "0.3.7").unwrap(),
            "cua-hub-macos-x64-0.3.7.tar.gz"
        );
    }

    #[test]
    fn redirect_location_parser_extracts_valid_release_tags() {
        assert_eq!(
            parse_tag_from_redirect_location(
                "https://github.com/jsshwqz/cua-hub/releases/tag/v0.3.7"
            )
            .as_deref(),
            Some("v0.3.7")
        );
        assert_eq!(
            parse_tag_from_redirect_location("/jsshwqz/cua-hub/releases/tag/v0.3.7?foo=1")
                .as_deref(),
            Some("v0.3.7")
        );
        assert_eq!(
            parse_tag_from_redirect_location("https://github.com/jsshwqz/cua-hub/releases"),
            None
        );
        assert_eq!(
            parse_tag_from_redirect_location(
                "https://github.com/jsshwqz/cua-hub/releases/tag/not-semver"
            ),
            None
        );
    }

    #[test]
    fn sha256_manifest_verification_catches_tampering() {
        let payload = b"cua-hub";
        let digest = cua_core::security::sha256_hex(payload);
        let manifest = format!("{digest}  cua-hub-linux-x64-0.3.7.tar.gz\n");
        verify_archive_sha256(payload, "cua-hub-linux-x64-0.3.7.tar.gz", &manifest).unwrap();
        assert!(
            verify_archive_sha256(b"tampered", "cua-hub-linux-x64-0.3.7.tar.gz", &manifest)
                .is_err()
        );
        assert!(verify_archive_sha256(payload, "other.tar.gz", &manifest).is_err());
    }

    #[test]
    fn sync_installed_skills_updates_existing_including_cursor_and_optional_default() {
        let dir = std::env::temp_dir().join(format!("cua-skill-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let claude_dir = dir.join(".claude/skills/cua-hub");
        let cursor_dir = dir.join(".cursor/skills/cua-hub");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&cursor_dir).unwrap();

        let synced = sync_installed_skills(b"updated skill", &dir, true).unwrap();
        assert_eq!(synced.len(), 3);
        assert!(dir.join(".gemini/config/skills/cua-hub/SKILL.md").exists());
        assert_eq!(
            std::fs::read_to_string(claude_dir.join("SKILL.md")).unwrap(),
            "updated skill"
        );
        assert_eq!(
            std::fs::read_to_string(cursor_dir.join("SKILL.md")).unwrap(),
            "updated skill"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_exe_state_does_not_block_other_agent_binaries_and_uses_short_error_backoff() {
        let mut state = UpdateStateFile {
            cached_latest_tag: Some("v0.3.7".into()),
            cached_latest_at: 10_000,
            executables: BTreeMap::new(),
        };
        // Agent A already updated to v0.3.7 at t=10_000.
        state.executables.insert(
            "/agent-a/cua-hub".into(),
            ExeUpdateState {
                current_version: "0.3.6".into(),
                latest_tag: Some("v0.3.7".into()),
                installed_tag: Some("v0.3.7".into()),
                last_checked_at: 10_000,
                last_ok: true,
                last_error: None,
            },
        );
        // Agent A stays quiet during 1h cooldown.
        assert!(!should_check_for_exe(
            &state,
            "/agent-a/cua-hub",
            "0.3.6",
            10_500,
            3_600
        ));
        // Agent B (different binary path!) MUST NOT be blocked by Agent A.
        assert!(should_check_for_exe(
            &state,
            "/agent-b/cua-hub",
            "0.3.6",
            10_010,
            3_600
        ));

        // Agent B previously checked at t=9_900 and saw 0.3.6 (ok); now Agent A
        // populated cached_latest_tag=v0.3.7 at t=10_000 -> Agent B acts immediately!
        state.executables.insert(
            "/agent-b/cua-hub".into(),
            ExeUpdateState {
                current_version: "0.3.6".into(),
                latest_tag: Some("v0.3.6".into()),
                installed_tag: None,
                last_checked_at: 9_900,
                last_ok: true,
                last_error: None,
            },
        );
        assert!(should_check_for_exe(
            &state,
            "/agent-b/cua-hub",
            "0.3.6",
            10_050,
            3_600
        ));

        // Agent C failed at t=10_000 -> backs off 15 minutes (900s), NOT 1h/6h.
        state.executables.insert(
            "/agent-c/cua-hub".into(),
            ExeUpdateState {
                current_version: "0.3.6".into(),
                latest_tag: None,
                installed_tag: None,
                last_checked_at: 10_000,
                last_ok: false,
                last_error: Some("timeout".into()),
            },
        );
        assert!(!should_check_for_exe(
            &state,
            "/agent-c/cua-hub",
            "0.3.6",
            10_500,
            3_600
        ));
        assert!(should_check_for_exe(
            &state,
            "/agent-c/cua-hub",
            "0.3.6",
            10_901,
            3_600
        ));
    }

    #[test]
    fn per_exe_lock_allows_parallel_updates_of_distinct_binaries() {
        let dir = std::env::temp_dir().join(format!("cua-auto-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lock_a = AutoUpdateLock::try_acquire(&dir, "/agent-a/cua-hub");
        assert!(lock_a.is_some());
        // Same exe is locked:
        assert!(AutoUpdateLock::try_acquire(&dir, "/agent-a/cua-hub").is_none());
        // Different exe is NOT locked:
        let lock_b = AutoUpdateLock::try_acquire(&dir, "/agent-b/cua-hub");
        assert!(lock_b.is_some());
        drop(lock_a);
        assert!(AutoUpdateLock::try_acquire(&dir, "/agent-a/cua-hub").is_some());
        drop(lock_b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_update_notice_fires_once_per_target_tag_and_resets_on_newer_tag() {
        publish_live_notice(Some(UpdateNotice {
            status: "updated_pending_restart".into(),
            current_version: "v0.3.6".into(),
            target_version: "v0.3.7".into(),
            executable: "/usr/local/bin/cua-hub".into(),
            message: "updated to v0.3.7".into(),
            last_error: None,
        }));
        let first = take_pending_mcp_notice();
        assert_eq!(
            first.as_ref().map(|n| n.target_version.as_str()),
            Some("v0.3.7")
        );
        // Second call for the same tag returns None (no spam).
        assert!(take_pending_mcp_notice().is_none());
        // Newer version resets announcement.
        publish_live_notice(Some(UpdateNotice {
            status: "updated_pending_restart".into(),
            current_version: "v0.3.6".into(),
            target_version: "v0.3.8".into(),
            executable: "/usr/local/bin/cua-hub".into(),
            message: "updated to v0.3.8".into(),
            last_error: None,
        }));
        assert_eq!(
            take_pending_mcp_notice()
                .as_ref()
                .map(|n| n.target_version.as_str()),
            Some("v0.3.8")
        );
        // Clean up global slot so other tests see None.
        publish_live_notice(None);
        assert!(current_update_notice().is_none());
    }

    #[test]
    fn replace_executable_safely_swaps_binary_and_sweeps_stale_old() {
        let dir = std::env::temp_dir().join(format!("cua-exe-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("cua-hub");
        let stale_old = dir.join("cua-hub.old.12345");
        let new_bin = dir.join("cua-hub.extracted");
        std::fs::write(&cur, b"old-bin").unwrap();
        std::fs::write(&stale_old, b"stale").unwrap();
        std::fs::write(&new_bin, b"new-bin").unwrap();
        replace_executable_safely(&cur, &new_bin).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"new-bin");
        assert!(!stale_old.exists(), "unlocked stale .old should be swept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_archive_unpacks_release_bundle_silently() {
        let dir = std::env::temp_dir().join(format!("cua-extract-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("src");
        let out = dir.join("out");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&out).unwrap();

        let bin_name = if cfg!(windows) {
            "cua-hub.exe"
        } else {
            "cua-hub"
        };
        std::fs::write(src.join(bin_name), b"binary-payload-v0.3.9").unwrap();
        std::fs::write(src.join("SKILL.md"), b"# cua-hub skill v0.3.9\n").unwrap();

        #[cfg(windows)]
        let archive = {
            let zip_path = dir.join("cua-hub-windows-x64-0.3.9.zip");
            let escaped_src = src.to_string_lossy().replace('\'', "''");
            let escaped_zip = zip_path.to_string_lossy().replace('\'', "''");
            let status = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &format!(
                        "Compress-Archive -Path '{escaped_src}\\*' -DestinationPath '{escaped_zip}' -Force"
                    ),
                ])
                .status()
                .expect("run powershell Compress-Archive");
            assert!(status.success(), "Compress-Archive failed");
            zip_path
        };

        #[cfg(not(windows))]
        let archive = {
            let tgz_path = dir.join("cua-hub-linux-x64-0.3.9.tar.gz");
            let status = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&tgz_path)
                .arg("-C")
                .arg(&src)
                .arg(".")
                .status()
                .expect("run tar -czf");
            assert!(status.success(), "tar -czf failed");
            tgz_path
        };

        extract_archive(&archive, &out).expect("extract_archive must succeed");
        assert_eq!(
            std::fs::read(out.join(bin_name)).unwrap(),
            b"binary-payload-v0.3.9"
        );
        assert_eq!(
            std::fs::read(out.join("SKILL.md")).unwrap(),
            b"# cua-hub skill v0.3.9\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
