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

static SPILL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillResult {
    pub text: String,
    pub spilled: bool,
    pub path: Option<PathBuf>,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub omitted_lines: usize,
    pub total_interactive: usize,
    pub kept_interactive: usize,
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

/// Extract the accessibility role token (e.g. `Button`, `Edit`, `SplitButton`)
/// from a tree line such as `[12] Button "OK"` or `  -[3] Edit "File:"`.
fn line_role(line: &str) -> &str {
    let mut s = line.trim_start();
    if let Some(rest) = s.strip_prefix(['+', '-']) {
        s = rest.trim_start();
    }
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            s = rest[end + 1..].trim_start();
        }
    }
    s.split_whitespace().next().unwrap_or("")
}

/// Top-priority actionable controls an AI actually clicks or types into.
/// `SplitButton` (often a column header in lists like `名称`/`日期`/`类型`) is
/// deliberately excluded so list headers cannot crowd out bottom dialog buttons.
fn is_core_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "Button"
            | "Edit"
            | "ComboBox"
            | "CheckBox"
            | "RadioButton"
            | "TabItem"
            | "MenuItem"
            | "Hyperlink"
            | "Link"
            | "textbox"
            | "button"
            | "combobox"
            | "checkbox"
            | "link"
    )
}

fn is_core_control_line(line: &str) -> bool {
    let role = line_role(line);
    // List-view inline property columns like `Edit "名称" #System.ItemNameDisplay`
    // are column headers/labels, not the dialog's primary input fields.
    is_core_interactive_role(role) && !line.contains("#System.")
}

fn is_high_signal_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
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

/// Priority rank: 0 = real primary controls, 1 = focused/state/action/diff or
/// non-header Edit nodes, 2 = secondary widgets (SplitButton headers, items),
/// 3 = plain filler text.
fn preview_priority(line: &str) -> u8 {
    if is_core_control_line(line) {
        return 0;
    }
    if preview_is_state_or_diff(line) {
        return 1;
    }
    if line_role(line) == "Edit" || line_role(line) == "textbox" {
        return 1;
    }
    if is_high_signal_line(line) {
        return 2;
    }
    3
}

fn preview_is_state_or_diff(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('+')
        || t.starts_with('-')
        || t.contains("FOCUSED")
        || t.contains("focused=true")
        || t.contains("checked=")
        || t.contains("selected=true")
        || t.contains("actions=")
}

fn build_compact_preview(
    full_text: &str,
    max_bytes: usize,
    saved_path: Option<&Path>,
) -> (String, usize, usize, usize) {
    let lines: Vec<&str> = full_text.lines().collect();
    let total_lines = lines.len();
    let total_interactive = lines
        .iter()
        .filter(|l| is_core_interactive_role(line_role(l)))
        .count();
    if total_lines == 0 {
        return (String::new(), 0, 0, 0);
    }
    if full_text.len() <= max_bytes {
        return (
            full_text.to_string(),
            0,
            total_interactive,
            total_interactive,
        );
    }

    // Reserve bytes for the honest footer and middle-gap omission markers so the
    // preview itself stays close to (or under) max_bytes.
    let marker_reserve = (max_bytes / 4).clamp(160, 480);
    let content_budget = max_bytes.saturating_sub(marker_reserve).max(512);
    let head_cap = content_budget * 22 / 100;
    let tail_cap = content_budget * 38 / 100;

    let mut selected = std::collections::BTreeSet::new();
    let try_add =
        |idx: usize, used: &mut usize, cap: usize, set: &mut std::collections::BTreeSet<usize>| {
            if set.contains(&idx) {
                return false;
            }
            let cost = lines[idx].len() + 1;
            if *used + cost > cap {
                return false;
            }
            *used += cost;
            set.insert(idx);
            true
        };

    // 1) Head anchors (window root, menu bar, address bar top) ~22% budget.
    let mut head_used = 0usize;
    for (idx, line) in lines.iter().enumerate().take(12) {
        let _ = try_add(idx, &mut head_used, head_cap, &mut selected);
        let _ = line;
    }

    // 2) Bottom action zone ~38% budget: walk from the end so bottom dialog
    //    inputs ("文件夹:") and confirm/cancel buttons always survive even when
    //    hundreds of list-header SplitButtons precede them.
    let tail_hard_cap = head_used + tail_cap;
    let mut tail_used = head_used;
    for pass in [0u8, 1u8] {
        for idx in (12..total_lines).rev() {
            if selected.contains(&idx) {
                continue;
            }
            let p = preview_priority(lines[idx]);
            let wanted = if pass == 0 { p == 0 } else { p == 1 };
            if !wanted {
                continue;
            }
            if tail_used >= tail_hard_cap {
                break;
            }
            let _ = try_add(idx, &mut tail_used, tail_hard_cap, &mut selected);
        }
    }
    let mut used_bytes = tail_used;

    // 3) Spend remaining budget on global core controls first (priority 0),
    //    then state/diff lines (priority 1), and only then secondary headers (2).
    for target_priority in [0u8, 1, 2] {
        for (idx, line) in lines.iter().enumerate() {
            if selected.contains(&idx) || preview_priority(line) != target_priority {
                continue;
            }
            let cost = line.len() + 1;
            if used_bytes + cost > content_budget {
                continue;
            }
            used_bytes += cost;
            selected.insert(idx);
        }
    }

    let kept = selected.len();
    let omitted = total_lines.saturating_sub(kept);
    let kept_interactive = selected
        .iter()
        .filter(|&&idx| is_core_interactive_role(line_role(lines[idx])))
        .count();

    let mut preview = String::with_capacity(used_bytes + marker_reserve + 128);
    let mut prev_idx: Option<usize> = None;
    for &idx in &selected {
        if let Some(prev) = prev_idx {
            if idx > prev + 1 {
                let gap = idx - prev - 1;
                preview.push_str(&format!(
                    "... ({gap} lines omitted in middle rows {}..={}) ...\n",
                    prev + 1,
                    idx - 1
                ));
            }
        }
        preview.push_str(lines[idx]);
        preview.push('\n');
        prev_idx = Some(idx);
    }

    let footer = if let Some(path) = saved_path {
        format!(
            "... ({omitted} lines omitted total; {kept_interactive}/{total_interactive} interactive controls shown; full {}B snapshot saved to {} — read that file or narrow with query/filter/depth for skipped rows)\n",
            full_text.len(),
            path.display()
        )
    } else {
        format!(
            "... ({omitted} lines omitted total; {kept_interactive}/{total_interactive} interactive controls shown; full {}B snapshot could not be written to disk)\n",
            full_text.len()
        )
    };
    preview.push_str(&footer);
    (preview, omitted, total_interactive, kept_interactive)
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
            total_interactive: 0,
            kept_interactive: 0,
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

    // Use the caller's budget for line selection and let build_compact_preview
    // reserve footer/marker space inside that budget.
    let preview_cap = budget_bytes;
    let (preview, omitted_lines, total_interactive, kept_interactive) =
        build_compact_preview(full_text, preview_cap, written_path.as_deref());

    SpillResult {
        text: preview,
        spilled: true,
        path: written_path,
        total_bytes,
        total_lines,
        omitted_lines,
        total_interactive,
        kept_interactive,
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

    #[test]
    fn file_picker_dialog_keeps_bottom_folder_edit_and_confirm_buttons() {
        let tmp = std::env::temp_dir().join(format!("cua_spill_picker_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        // Reproduce the real Windows "选择扩展目录" tree that dropped the bottom
        // buttons in practice: many SplitButton column headers and `#System.` cell
        // Edit rows precede the bottom `文件夹:` input and `选择文件夹` button.
        let mut full = String::from("[0] Window \"选择扩展目录\" (0,0,800,600)\n");
        full.push_str("  [1] ToolBar \"地址\" (0,28,800,32)\n");
        full.push_str("    [2] SplitButton \"浏览历史记录\" (40,30,120,28)\n");
        full.push_str("  [3] Pane \"文件夹视图\" (10,80,780,420)\n");
        full.push_str("    [4] SplitButton \"名称\" (12,82,180,24)\n");
        full.push_str("    [5] SplitButton \"修改日期\" (194,82,140,24)\n");
        full.push_str("    [6] SplitButton \"类型\" (336,82,90,24)\n");
        for i in 0..60 {
            let y = 110 + i * 6;
            full.push_str(&format!(
                "    [{}] Edit \"文件夹项目{i}\" #System.ItemNameDisplay (14,{y},170,20)\n",
                10 + i * 4
            ));
            full.push_str(&format!(
                "    [{}] Text \"2026/12/28\" #System.ItemDateModified (194,{y},140,20)\n",
                11 + i * 4
            ));
            full.push_str(&format!(
                "    [{}] Text \"文件夹\" #System.ItemType (336,{y},90,20)\n",
                12 + i * 4
            ));
            full.push_str(&format!(
                "    [{}] ListItem \"占位行{i}\" actions=Invoke (10,{y},700,22)\n",
                13 + i * 4
            ));
        }
        full.push_str("  [900] Text \"文件夹:\" (12,512,60,20)\n");
        full.push_str("  [901] Edit \"文件夹:\" (75,510,500,24)\n");
        full.push_str("  [902] Button \"选择文件夹\" actions=Invoke (590,508,120,30)\n");
        full.push_str("  [903] Button \"取消\" actions=Invoke (715,508,70,30)\n");
        assert!(full.len() > 6_144);

        let res = maybe_spill_to_dir(&tmp, "picker", &full, 6_144);
        assert!(res.spilled);
        let path = res.path.expect("spilled file path");
        assert!(path.exists());
        assert!(
            res.text.contains("Button \"选择文件夹\""),
            "bottom confirm button must survive inline budget; preview:\n{}",
            res.text
        );
        assert!(res.text.contains("Button \"取消\""));
        assert!(res.text.contains("Edit \"文件夹:\""));
        assert!(res.kept_interactive >= 4);
        assert!(res.omitted_lines > 100);
        // Omitted line count matches real omitted source lines (markers excluded).
        let kept_source_lines = res
            .text
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                (t.starts_with('[') || t.starts_with("+[") || t.starts_with("-["))
                    && !t.starts_with("[O")
            })
            .count();
        assert_eq!(res.total_lines - res.omitted_lines, kept_source_lines);
        // Discontinuous selection explicitly marks gaps in the middle.
        assert!(res.text.contains("lines omitted in middle rows"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tight_budget_prioritizes_real_buttons_over_splitbutton_headers() {
        let tmp = std::env::temp_dir().join(format!("cua_spill_tight_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mut full = String::from("[0] Window \"Dialog\"\n");
        for i in 0..40 {
            full.push_str(&format!(
                "[{i}] SplitButton \"ColumnHeader{i} long caption that used to eat budget\" actions=Invoke (10,{y},200,24)\n",
                y = 30 + i * 26
            ));
        }
        for i in 0..40 {
            full.push_str(&format!(
                "[{}] Edit \"cell{i}\" #System.ItemNameDisplay (10,{y},200,20)\n",
                100 + i,
                y = 1100 + i * 22
            ));
        }
        full.push_str(
            "[900] Button \"OK\" (300,560,80,28)\n[901] Button \"Cancel\" (390,560,80,28)\n",
        );

        let res = maybe_spill_to_dir(&tmp, "tight", &full, 1_500);
        assert!(res.spilled);
        assert!(res.text.contains("Button \"OK\""), "preview:\n{}", res.text);
        assert!(res.text.contains("Button \"Cancel\""));
        assert!(
            res.text.len() <= 1_500,
            "preview should stay within caller budget 1500B, got {}B",
            res.text.len()
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
