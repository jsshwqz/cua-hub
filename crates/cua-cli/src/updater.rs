//! Native `cua-hub update` self-updater and cross-platform Skill synchronizer.
//!
//! Fetches the target GitHub Release manifest, verifies `SHA256SUMS.txt` using
//! `cua_core::security::sha256_hex`, atomically replaces the current binary
//! (renaming locked `.exe` to `.old` on Windows), and updates installed `SKILL.md`
//! files across Antigravity / Claude / Codex / Agents skill roots.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

const REPO_API_BASE: &str = "https://api.github.com/repos/jsshwqz/cua-hub";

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

pub async fn run_update(
    check_only: bool,
    target_version: Option<String>,
    install_skill: bool,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .user_agent(format!("cua-hub/{}", env!("CARGO_PKG_VERSION")))
        .build()?;
    let release_url = match target_version {
        Some(ref v) => {
            let tag = if v.starts_with('v') {
                v.clone()
            } else {
                format!("v{v}")
            };
            format!("{REPO_API_BASE}/releases/tags/{tag}")
        }
        None => format!("{REPO_API_BASE}/releases/latest"),
    };

    let release: Value = client
        .get(&release_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let tag = release["tag_name"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing tag_name in release payload"))?;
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

    let asset_name = platform_asset_name(std::env::consts::OS, std::env::consts::ARCH, tag)?;
    let assets = release["assets"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("release {tag} has no assets"))?;
    let asset_url = assets
        .iter()
        .find(|a| a["name"].as_str() == Some(&asset_name))
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or_else(|| anyhow::anyhow!("asset `{asset_name}` not found in release {tag}"))?;

    println!("downloading {asset_name}...");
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
        println!("sha256 verified OK");
    }

    let tmp_dir = std::env::temp_dir().join(format!("cua-hub-update-{}", std::process::id()));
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
    replace_executable_safely(&current_exe, &extracted_bin)?;

    let skill_bytes = std::fs::read(extract_dir.join("SKILL.md"))
        .unwrap_or_else(|_| SKILL_MD_EMBEDDED.as_bytes().to_vec());
    let synced = sync_installed_skills(&skill_bytes, &home_dir(), install_skill)?;
    let _ = std::fs::remove_dir_all(&tmp_dir);

    println!("updated binary: {}", current_exe.display());
    for p in &synced {
        println!("synced skill:   {}", p.display());
    }
    Ok(())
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
