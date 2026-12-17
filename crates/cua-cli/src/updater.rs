//! Native `cua-hub update` self-updater and cross-platform Skill synchronizer.
//!
//! Fetches the target GitHub Release manifest, verifies `SHA256SUMS.txt` using
//! `cua_core::security::sha256_hex`, atomically replaces the current binary
//! (renaming locked `.exe` to `.old` on Windows), and updates installed `SKILL.md`
//! files across Antigravity / Claude / Codex / Agents skill roots.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde_json::Value;

const REPO_API_BASE: &str = "https://api.github.com/repos/jsshwqz/cua-hub";
const AUTO_CHECK_INTERVAL_SECS: u64 = 6 * 60 * 60;
const AUTO_UPDATE_LOCK_STALE_SECS: u64 = 30 * 60;

const SKILL_MD_EMBEDDED: &str = include_str!("../../../skills/cua-hub/SKILL.md");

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

/// Replace `current_exe` safely with `new_bin` (renaming active `.exe` to `.old` on Windows).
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

    let parent = current_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let staged = parent.join(format!(
        ".{}.new.{}",
        current_exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("cua-hub"),
        std::process::id()
    ));
    std::fs::copy(new_bin, &staged)?;

    if std::fs::rename(&staged, current_exe).is_ok() {
        return Ok(());
    }

    // Windows locks running `.exe` against overwrite, but allows renaming in-place.
    let backup = current_exe.with_file_name(format!(
        "{}.old",
        current_exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("cua-hub.exe")
    ));
    let _ = std::fs::remove_file(&backup);
    std::fs::rename(current_exe, &backup)
        .with_context(|| format!("rename running binary to {}", backup.display()))?;
    if let Err(e) = std::fs::rename(&staged, current_exe) {
        let _ = std::fs::rename(&backup, current_exe);
        return Err(e.into());
    }
    Ok(())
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

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("cua-hub/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build GitHub release HTTP client")
}

async fn fetch_release(client: &reqwest::Client, target_version: Option<&str>) -> Result<Value> {
    let release_url = match target_version {
        Some(v) => {
            let tag = if v.starts_with('v') {
                v.to_string()
            } else {
                format!("v{v}")
            };
            format!("{REPO_API_BASE}/releases/tags/{tag}")
        }
        None => format!("{REPO_API_BASE}/releases/latest"),
    };
    let release = client
        .get(&release_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("fetch GitHub release from {release_url}"))?
        .error_for_status()
        .with_context(|| format!("GitHub release request failed for {release_url}"))?
        .json::<Value>()
        .await
        .context("decode GitHub release response")?;
    Ok(release)
}

fn release_tag(release: &Value) -> Result<&str> {
    release["tag_name"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing tag_name in release payload"))
}

struct InstalledRelease {
    executable: PathBuf,
    synced_skills: Vec<PathBuf>,
}

async fn install_release(
    client: &reqwest::Client,
    release: &Value,
    tag: &str,
    install_skill: bool,
    verbose: bool,
) -> Result<InstalledRelease> {
    let asset_name = platform_asset_name(std::env::consts::OS, std::env::consts::ARCH, tag)?;
    let assets = release["assets"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("release {tag} has no assets"))?;
    let asset_url = assets
        .iter()
        .find(|a| a["name"].as_str() == Some(&asset_name))
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or_else(|| anyhow::anyhow!("asset `{asset_name}` not found in release {tag}"))?;

    if verbose {
        eprintln!("downloading {asset_name}...");
    }
    let archive_bytes = client
        .get(asset_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    if let Some(sums_url) = assets
        .iter()
        .find(|a| a["name"].as_str() == Some("SHA256SUMS.txt"))
        .and_then(|a| a["browser_download_url"].as_str())
    {
        let manifest = client
            .get(sums_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        verify_archive_sha256(&archive_bytes, &asset_name, &manifest)?;
        if verbose {
            eprintln!("sha256 verified OK");
        }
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
    let status = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive_path)
        .arg("-C")
        .arg(&extract_dir)
        .status()
        .context("invoke `tar` to extract release archive")?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        bail!("failed to extract `{asset_name}` via tar");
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

pub async fn run_update(
    check_only: bool,
    target_version: Option<String>,
    install_skill: bool,
) -> Result<()> {
    let client = http_client()?;
    let release = fetch_release(&client, target_version.as_deref()).await?;
    let tag = release_tag(&release)?;
    let current = env!("CARGO_PKG_VERSION");
    let newer = is_newer_version(current, tag);

    println!("current: v{current}");
    println!("latest:  {tag}");

    if check_only {
        if newer {
            println!("update available: run `cua-hub update` to upgrade");
        } else {
            println!("up to date");
        }
        return Ok(());
    }

    if !newer && target_version.is_none() {
        let synced =
            sync_installed_skills(SKILL_MD_EMBEDDED.as_bytes(), &home_dir(), install_skill)?;
        println!("already up to date (synced {} skill file(s))", synced.len());
        return Ok(());
    }

    let installed = install_release(&client, &release, tag, install_skill, true).await?;
    println!("updated binary: {}", installed.executable.display());
    for path in &installed.synced_skills {
        println!("synced skill:   {}", path.display());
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

fn should_auto_check(state_path: &Path, now: u64, interval_secs: u64) -> bool {
    if interval_secs == 0 {
        return true;
    }
    let Ok(raw) = std::fs::read_to_string(state_path) else {
        return true;
    };
    let Some(last_checked) = raw
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<u64>().ok())
    else {
        return true;
    };
    now < last_checked || now.saturating_sub(last_checked) >= interval_secs
}

fn recorded_installed_tag(state_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(state_path).ok()?;
    raw.lines()
        .nth(1)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(ToOwned::to_owned)
}

fn record_auto_check(state_path: &Path, now: u64, installed_tag: Option<&str>) {
    if let Some(parent) = state_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = match installed_tag {
        Some(tag) => format!("{now}\n{tag}\n"),
        None => format!("{now}\n"),
    };
    let _ = std::fs::write(state_path, body);
}

struct AutoUpdateLock {
    path: PathBuf,
}

impl AutoUpdateLock {
    fn try_acquire(dir: &Path) -> Option<Self> {
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join("auto-update.lock");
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
/// processes. It never writes to stdout (stdio MCP owns that channel), never
/// blocks command startup, and never stops the server if an update fails.
async fn auto_update_once() -> Result<()> {
    if !auto_update_enabled() {
        return Ok(());
    }

    let dir = auto_update_dir();
    let state_path = dir.join("update-check.ts");
    let now = now_unix_secs();
    if !should_auto_check(&state_path, now, auto_update_interval_secs()) {
        return Ok(());
    }

    let Some(_lock) = AutoUpdateLock::try_acquire(&dir) else {
        return Ok(());
    };
    let client = http_client()?;
    let release = fetch_release(&client, None).await?;
    let tag = release_tag(&release)?;
    let current = env!("CARGO_PKG_VERSION");

    if !is_newer_version(current, tag) {
        record_auto_check(&state_path, now, None);
        tracing::debug!(current, tag, "cua-hub is up to date");
        return Ok(());
    }

    // A long-running process keeps reporting its old compiled version after it
    // has already swapped the executable on disk. Do not download the same
    // release again on every background tick; the next process start loads it.
    if recorded_installed_tag(&state_path).as_deref() == Some(tag) {
        record_auto_check(&state_path, now, Some(tag));
        return Ok(());
    }

    eprintln!(
        "[cua-hub] new GitHub Release {tag} available (current v{current}); updating in background..."
    );
    match install_release(&client, &release, tag, false, false).await {
        Ok(installed) => {
            record_auto_check(&state_path, now, Some(tag));
            eprintln!(
                "[cua-hub] updated to {tag} at {}. Restart cua-hub to use the new version.",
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
            // Remember the attempt so a bad release or offline cache cannot
            // trigger a download on every single MCP client reconnect.
            record_auto_check(&state_path, now, None);
            Err(error.context(format!(
                "automatic update to {tag} failed; continuing with v{current}"
            )))
        }
    }
}

/// Long-lived background worker for `cua-hub serve` / `cua-hub console`.
pub async fn watch_for_updates() {
    loop {
        if let Err(error) = auto_update_once().await {
            tracing::warn!(error = %error, "automatic update from GitHub Releases failed");
        }
        if !auto_update_enabled() {
            return;
        }
        let configured = auto_update_interval_secs();
        // Zero means "check on every new process start"; a resident worker still
        // waits before polling again so it can never spin in a hot loop.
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
    fn semver_comparison_and_asset_names() {
        assert!(is_newer_version("0.2.0", "v0.2.1"));
        assert!(is_newer_version("0.2.1", "0.3.0"));
        assert!(!is_newer_version("0.2.1", "v0.2.1"));
        assert!(!is_newer_version("0.2.2", "v0.2.1"));

        assert_eq!(
            platform_asset_name("windows", "x86_64", "v0.2.1").unwrap(),
            "cua-hub-windows-x64-0.2.1.zip"
        );
        assert_eq!(
            platform_asset_name("linux", "x86_64", "0.2.1").unwrap(),
            "cua-hub-linux-x64-0.2.1.tar.gz"
        );
        assert_eq!(
            platform_asset_name("macos", "aarch64", "0.2.1").unwrap(),
            "cua-hub-macos-arm64-0.2.1.tar.gz"
        );
        assert_eq!(
            platform_asset_name("macos", "x86_64", "0.2.1").unwrap(),
            "cua-hub-macos-x64-0.2.1.tar.gz"
        );
    }

    #[test]
    fn sha256_manifest_verification_catches_tampering() {
        let payload = b"cua-hub";
        let digest = cua_core::security::sha256_hex(payload);
        let manifest = format!("{digest}  cua-hub-linux-x64-0.2.1.tar.gz\n");
        verify_archive_sha256(payload, "cua-hub-linux-x64-0.2.1.tar.gz", &manifest).unwrap();
        assert!(
            verify_archive_sha256(b"tampered", "cua-hub-linux-x64-0.2.1.tar.gz", &manifest)
                .is_err()
        );
        assert!(verify_archive_sha256(payload, "other.tar.gz", &manifest).is_err());
    }

    #[test]
    fn sync_installed_skills_updates_existing_and_optional_default() {
        let dir = std::env::temp_dir().join(format!("cua-skill-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let claude_dir = dir.join(".claude/skills/cua-hub");
        std::fs::create_dir_all(&claude_dir).unwrap();

        let synced = sync_installed_skills(b"updated skill", &dir, true).unwrap();
        assert_eq!(synced.len(), 2);
        assert!(dir.join(".gemini/config/skills/cua-hub/SKILL.md").exists());
        assert_eq!(
            std::fs::read_to_string(claude_dir.join("SKILL.md")).unwrap(),
            "updated skill"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_check_state_rate_limits_within_interval() {
        let dir = std::env::temp_dir().join(format!("cua-auto-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("update-check.ts");
        assert!(should_auto_check(&state, 1_000, 3_600));
        record_auto_check(&state, 1_000, Some("v0.3.1"));
        assert!(!should_auto_check(&state, 4_599, 3_600));
        assert!(should_auto_check(&state, 4_600, 3_600));
        assert!(should_auto_check(&state, 1, 3_600));
        assert_eq!(recorded_installed_tag(&state).as_deref(), Some("v0.3.1"));
        assert!(should_auto_check(&state, 1_000, 0));
        record_auto_check(&state, 2_000, None);
        assert_eq!(recorded_installed_tag(&state), None);
        assert!(!should_auto_check(&state, 2_001, 3_600));
        std::fs::write(&state, "not-a-timestamp").unwrap();
        assert!(should_auto_check(&state, 1_000, 3_600));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_update_lock_is_single_instance_and_reusable_after_drop() {
        let dir = std::env::temp_dir().join(format!("cua-auto-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = AutoUpdateLock::try_acquire(&dir);
        assert!(first.is_some());
        assert!(AutoUpdateLock::try_acquire(&dir).is_none());
        drop(first);
        assert!(AutoUpdateLock::try_acquire(&dir).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_executable_safely_swaps_binary() {
        let dir = std::env::temp_dir().join(format!("cua-exe-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("cua-hub");
        let new_bin = dir.join("cua-hub.extracted");
        std::fs::write(&cur, b"old-bin").unwrap();
        std::fs::write(&new_bin, b"new-bin").unwrap();
        replace_executable_safely(&cur, &new_bin).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"new-bin");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
