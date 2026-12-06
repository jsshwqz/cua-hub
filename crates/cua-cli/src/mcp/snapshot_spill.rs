//! Automatic disk spill for oversized desktop/browser accessibility snapshots.
//!
//! Large Electron/Chromium trees can easily exceed 30–100KB and flood the host
//! agent's context window. When a snapshot exceeds `inline_budget_bytes()`
//! (default 6KB), the full text is atomically persisted under `data/snapshots/`
//! and only a compact summary (prioritizing actionable controls) plus the file
//! path is returned inline.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Default threshold (bytes) above which snapshots spill to `data/snapshots/`.
pub const DEFAULT_SNAPSHOT_INLINE_BYTES: usize = 6_144;
/// Compact preview cap (bytes) returned inline when a snapshot spills.
pub const SPILL_PREVIEW_BYTES: usize = 3_584;

static SPILL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillResult {
    pub text: String,
    pub spilled: bool,
    pub path: Option<PathBuf>,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub omitted_lines: usize,
}

pub fn snapshots_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CUA_HUB_SNAPSHOTS_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from("data/snapshots")
}

pub fn inline_budget_bytes() -> usize {
    std::env::var("CUA_HUB_SNAPSHOT_INLINE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1_024, 262_144))
        .unwrap_or(DEFAULT_SNAPSHOT_INLINE_BYTES)
}

fn is_high_signal_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Unified diff changes and interactive control types deserve priority in previews.
    if trimmed.starts_with('+')
        || trimmed.starts_with('-')
        || trimmed.contains("FOCUSED")
        || trimmed.contains("checked=")
        || trimmed.contains("selected=true")
        || trimmed.contains("actions=")
    {
        return true;
    }
    [
        "Button",
        "Edit",
        "ComboBox",
        "CheckBox",
        "RadioButton",
        "TabItem",
        "MenuItem",
        "Hyperlink",
        "Link",
        "textbox",
        "button",
        "combobox",
        "checkbox",
        "link",
    ]
    .iter()
    .any(|kw| trimmed.contains(kw))
}

fn build_compact_preview(full_text: &str, max_bytes: usize) -> (String, usize) {
    let lines: Vec<&str> = full_text.lines().collect();
    if lines.is_empty() {
        return (String::new(), 0);
    }

    let mut chosen_idx: Vec<usize> = Vec::new();
    let mut used_bytes = 0usize;

    // 1) Always keep the first 12 header/top lines for structure context.
    for (idx, line) in lines.iter().enumerate().take(12) {
        let add = line.len() + 1;
        if used_bytes + add > max_bytes {
            break;
        }
        chosen_idx.push(idx);
        used_bytes += add;
    }

    // 2) Fill remaining preview budget with high-signal interactive controls.
    for (idx, line) in lines.iter().enumerate().skip(12) {
        if !is_high_signal_line(line) {
            continue;
        }
        let add = line.len() + 1;
        if used_bytes + add > max_bytes {
            break;
        }
        chosen_idx.push(idx);
        used_bytes += add;
    }

    // 3) If still roomy, append sequential lines from index 12 onward.
    if used_bytes * 2 < max_bytes {
        for (idx, line) in lines.iter().enumerate().skip(12) {
            if chosen_idx.contains(&idx) {
                continue;
            }
            let add = line.len() + 1;
            if used_bytes + add > max_bytes {
                break;
            }
            chosen_idx.push(idx);
            used_bytes += add;
        }
    }

    chosen_idx.sort_unstable();
    let kept = chosen_idx.len();
    let mut preview = String::with_capacity(used_bytes + 64);
    for idx in chosen_idx {
        preview.push_str(lines[idx]);
        preview.push('\n');
    }
    let omitted = lines.len().saturating_sub(kept);
    (preview, omitted)
}

/// Spill `full_text` to `dir/<prefix>-<seq>.txt` if it exceeds `budget_bytes`.
pub fn maybe_spill_to_dir(
    dir: &Path,
    prefix: &str,
    full_text: &str,
    budget_bytes: usize,
) -> SpillResult {
    let total_bytes = full_text.len();
    let total_lines = full_text.lines().count();
    if total_bytes <= budget_bytes {
        return SpillResult {
            text: full_text.to_string(),
            spilled: false,
            path: None,
            total_bytes,
            total_lines,
            omitted_lines: 0,
        };
    }

    let safe_prefix: String = prefix
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let filename = format!("{safe_prefix}-{ts}-{}-{seq}.txt", std::process::id());
    let dest = dir.join(&filename);
    let written_path = if std::fs::create_dir_all(dir).is_ok() {
        let tmp = dir.join(format!(".{filename}.tmp"));
        if std::fs::write(&tmp, full_text).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
            Some(dest)
        } else {
            let _ = std::fs::remove_file(&tmp);
            None
        }
    } else {
        None
    };

    let preview_cap = SPILL_PREVIEW_BYTES.min(budget_bytes);
    let (mut preview, omitted_lines) = build_compact_preview(full_text, preview_cap);
    if let Some(ref p) = written_path {
        preview.push_str(&format!(
            "... ({omitted_lines} lines omitted; full {total_bytes}B snapshot saved to {})\n",
            p.display()
        ));
    } else {
        preview.push_str(&format!(
            "... ({omitted_lines} lines omitted from {total_bytes}B snapshot)\n"
        ));
    }

    SpillResult {
        text: preview,
        spilled: true,
        path: written_path,
        total_bytes,
        total_lines,
        omitted_lines,
    }
}

pub fn maybe_spill_snapshot(prefix: &str, full_text: &str) -> SpillResult {
    maybe_spill_to_dir(&snapshots_dir(), prefix, full_text, inline_budget_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_snapshot_stays_inline_without_disk_write() {
        let tmp = std::env::temp_dir().join(format!("cua_spill_small_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let text = "[0] Window \"Notes\"\n[1] Button \"Save\" (10,10,80,30)\n";
        let res = maybe_spill_to_dir(&tmp, "win", text, 6_144);
        assert!(!res.spilled);
        assert!(res.path.is_none());
        assert_eq!(res.text, text);
        assert!(!tmp.exists());
    }

    #[test]
    fn oversized_snapshot_spills_atomically_and_prioritizes_controls() {
        let tmp = std::env::temp_dir().join(format!("cua_spill_big_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mut full = String::new();
        for i in 0..200 {
            if i == 150 {
                full.push_str("[150] Button \"Submit Order\" actions=Invoke (10,20,100,30)\n");
            } else {
                full.push_str(&format!(
                    "[{i}] Text \"filler paragraph content line number {i} with extra padding\"\n"
                ));
            }
        }
        let res = maybe_spill_to_dir(&tmp, "window_42", &full, 1_500);
        assert!(res.spilled);
        let path = res.path.expect("spilled file path");
        assert!(path.exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
        assert!(res.text.contains("Submit Order"));
        assert!(res.text.contains("lines omitted"));
        assert!(res.omitted_lines > 50);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
