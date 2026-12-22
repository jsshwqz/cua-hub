//! Zero-wait repeated-dialog auto-learning memory, active-dialog classifier,
//! and multi-popup drain loop.
//!
//! Solves two real-world desktop automation bottlenecks:
//! 1. **Repeated identical/similar benign popups**: Once the agent (or human)
//!    dismisses a benign alert/confirmation popup (no editable form fields,
//!    never high-risk, never `FORBIDDEN_APPS`), `SessionDialogMemory` caches
//!    its normalized fingerprint so the 2nd..Nth occurrence — including
//!    back-to-back consecutive popups — drains locally in milliseconds with
//!    zero LLM round-trips.
//! 2. **First-time popup latency**: `extract_dialog_summary` produces a compact
//!    structured `active_dialog` summary (title, body, buttons, risk flag) that
//!    `window_state` / `sense` embeds immediately without needing a second
//!    `include_related=true` round-trip.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cua_core::security::{
    app_key_candidates, is_forbidden_app, is_high_risk_dialog, normalize_app_key,
    sanitize_untrusted_line, DialogAutoAction, DialogRule, DialogRuleStore,
};
use serde_json::{json, Value};

use super::flow::{parse_semantic_selector, target_to_json, SemanticSelector};
use super::tools_desktop::{resolve_window_arg, window_arg_id};

/// Session-learned benign dialog entries live for 30 minutes by default.
const SESSION_RULE_TTL_SECS: u64 = 1_800;
/// Cap in-memory session dialog entries to prevent unbounded growth.
const MAX_SESSION_RULES: usize = 64;
/// Number of identical-action dismissals before a number-masked template rule
/// activates automatically (exact matches activate immediately after 1).
const TEMPLATE_PROMOTION_THRESHOLD: u32 = 2;
/// Hard cap on consecutive dialogs drained in a single action turn.
pub(super) const MAX_CONSECUTIVE_AUTO_DIALOGS: usize = 16;

tokio::task_local! {
    static IN_DIALOG_GUARD: bool;
    static IN_FLOW_EXEC: bool;
}

pub(super) fn is_in_dialog_guard() -> bool {
    IN_DIALOG_GUARD.try_with(|v| *v).unwrap_or(false)
}

pub(super) fn is_in_flow_exec() -> bool {
    IN_FLOW_EXEC.try_with(|v| *v).unwrap_or(false)
}

pub(super) async fn scope_flow_exec<F, T>(fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    IN_FLOW_EXEC.scope(true, fut).await
}

async fn scope_dialog_guard<F, T>(fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    IN_DIALOG_GUARD.scope(true, fut).await
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Compact semantic summary of a visible popup/modal dialog window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DialogSummary {
    pub window_id: u32,
    pub pid: u32,
    pub app: String,
    pub title: String,
    pub body: String,
    pub buttons: Vec<String>,
    pub has_editable_fields: bool,
    pub high_risk: bool,
    pub focused: bool,
}

impl DialogSummary {
    pub(super) fn to_json(&self) -> Value {
        let body_preview: String = self.body.chars().take(280).collect();
        let learnable = is_auto_learnable(self);
        let hint = if self.high_risk {
            "High-risk dialog detected; NEVER auto-dismiss — review carefully or pause_for_human."
        } else if self.has_editable_fields {
            "Interactive form dialog detected; fill required fields or press Escape to cancel."
        } else {
            "Active modal dialog detected. Dismiss with key Return/Escape or click button; identical benign repeats in this session will auto-dismiss locally."
        };
        json!({
            "window_id": self.window_id,
            "app": self.app,
            "title": self.title,
            "body": body_preview,
            "buttons": self.buttons,
            "has_editable_fields": self.has_editable_fields,
            "high_risk": self.high_risk,
            "auto_learnable": learnable,
            "focused": self.focused,
            "hint": hint,
        })
    }
}

fn is_window_chrome_button(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "close"
            | "minimize"
            | "maximize"
            | "restore"
            | "system"
            | "关闭"
            | "最小化"
            | "最大化"
            | "还原"
            | "系统"
    )
}

fn is_editable_control_type(ct: &str) -> bool {
    matches!(
        ct,
        "Edit" | "Document" | "ComboBox" | "Spinner" | "Password" | "RichEdit"
    )
}

/// Extract structured dialog metadata (body text, real action buttons, editable
/// controls, high-risk classification) from a popup window's UIA/AT-SPI snapshot.
pub(super) fn extract_dialog_summary(
    win: &cua_io::WindowInfo,
    snap: &cua_engine_access::UiSnapshot,
) -> DialogSummary {
    let title = sanitize_untrusted_line(&win.title);
    let title_lower = title.to_ascii_lowercase();
    let mut buttons: Vec<String> = Vec::new();
    let mut body_parts: Vec<String> = Vec::new();
    let mut has_editable_fields = false;

    for node in &snap.nodes {
        let ct = node.control_type.as_str();
        if is_editable_control_type(ct) {
            has_editable_fields = true;
        }
        let clean_name = sanitize_untrusted_line(&node.name);
        if ct == "Button" {
            if !clean_name.is_empty()
                && !is_window_chrome_button(&clean_name)
                && !buttons.iter().any(|b| b.eq_ignore_ascii_case(&clean_name))
                && buttons.len() < 10
            {
                buttons.push(clean_name);
            }
            continue;
        }
        if matches!(
            ct,
            "Text" | "Static" | "Label" | "Dialog" | "Pane" | "ListItem"
        ) && !clean_name.is_empty()
        {
            let lower = clean_name.to_ascii_lowercase();
            if lower != title_lower
                && !is_window_chrome_button(&clean_name)
                && !body_parts
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&clean_name))
            {
                body_parts.push(clean_name);
            }
        }
        if !node.value.trim().is_empty() && !is_editable_control_type(ct) {
            let clean_val = sanitize_untrusted_line(&node.value);
            if !clean_val.is_empty()
                && !body_parts
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&clean_val))
            {
                body_parts.push(clean_val);
            }
        }
    }

    // Remove any body line that merely duplicates a button label.
    body_parts.retain(|part| !buttons.iter().any(|b| b.eq_ignore_ascii_case(part)));

    let mut body = body_parts.join(" | ");
    if body.chars().count() > 600 {
        body = body.chars().take(600).collect();
    }

    let high_risk = is_forbidden_app(&win.app, &title) || is_high_risk_dialog(&title, &body);

    DialogSummary {
        window_id: win.id,
        pid: win.pid,
        app: win.app.clone(),
        title,
        body,
        buttons,
        has_editable_fields,
        high_risk,
        focused: win.focused,
    }
}

/// Strictly gates whether a dismissed popup may enter `SessionDialogMemory`.
/// Never learns high-risk/forbidden dialogs, editable forms (Save As / Login /
/// Properties), or windows without explicit dialog buttons.
pub(super) fn is_auto_learnable(summary: &DialogSummary) -> bool {
    !summary.high_risk
        && !summary.has_editable_fields
        && !summary.buttons.is_empty()
        && (!summary.title.is_empty() || !summary.body.is_empty())
}

/// Collapse whitespace and lowercase for exact repeat matching.
pub(super) fn normalize_exact_body(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Normalize varying numeric/quoted identifiers (e.g. `KM1` -> `KM{#}`, `123` -> `{#}`,
/// `"foo.zw1"` -> `"{#}"`) while keeping all surrounding words intact so semantic
/// safety checks and distinct prompts never collide.
pub(super) fn normalize_template_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        // Mask quoted tokens ("...", '...', “...”, 「...」)
        let close_quote = match ch {
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            _ => None,
        };
        if let Some(end_q) = close_quote {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == end_q) {
                if rel_end > 0 && rel_end <= 64 {
                    out.push(ch);
                    out.push_str("{#}");
                    out.push(end_q);
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        // Mask hexadecimal literals (0x1A2B) and decimal numbers (12, 3.14)
        if ch == '0'
            && i + 2 < chars.len()
            && matches!(chars[i + 1], 'x' | 'X')
            && chars[i + 2].is_ascii_hexdigit()
        {
            out.push_str("{#}");
            i += 2;
            while i < chars.len() && chars[i].is_ascii_hexdigit() {
                i += 1;
            }
            continue;
        }
        if ch.is_ascii_digit() {
            out.push_str("{#}");
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    normalize_exact_body(&out)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DialogFingerprint {
    app: String,
    title: String,
    body: String,
    buttons: Vec<String>,
}

fn build_fingerprint(summary: &DialogSummary, template: bool) -> DialogFingerprint {
    let mut buttons: Vec<String> = summary
        .buttons
        .iter()
        .map(|b| b.trim().to_ascii_lowercase())
        .collect();
    buttons.sort();
    buttons.dedup();
    DialogFingerprint {
        app: normalize_app_key(&summary.app),
        title: summary.title.trim().to_ascii_lowercase(),
        body: if template {
            normalize_template_body(&summary.body)
        } else {
            normalize_exact_body(&summary.body)
        },
        buttons,
    }
}

#[derive(Debug, Clone)]
struct LearnedEntry {
    id: String,
    action: DialogAutoAction,
    confirmations: u32,
    auto_hits: u32,
    updated_at: u64,
    sample_app: String,
    sample_title: String,
    sample_body: String,
}

#[derive(Debug, Default)]
pub(super) struct SessionDialogMemory {
    exact: HashMap<DialogFingerprint, LearnedEntry>,
    template: HashMap<DialogFingerprint, LearnedEntry>,
    next_id: u64,
}

impl SessionDialogMemory {
    pub(super) fn is_empty(&self, now_secs: u64) -> bool {
        let has_exact = self
            .exact
            .values()
            .any(|e| now_secs.saturating_sub(e.updated_at) < SESSION_RULE_TTL_SECS);
        if has_exact {
            return false;
        }
        self.template.values().any(|e| {
            e.confirmations >= TEMPLATE_PROMOTION_THRESHOLD
                && now_secs.saturating_sub(e.updated_at) < SESSION_RULE_TTL_SECS
        })
    }

    fn prune_expired(&mut self, now_secs: u64) {
        self.exact
            .retain(|_, e| now_secs.saturating_sub(e.updated_at) < SESSION_RULE_TTL_SECS);
        self.template
            .retain(|_, e| now_secs.saturating_sub(e.updated_at) < SESSION_RULE_TTL_SECS);
        while self.exact.len() > MAX_SESSION_RULES {
            if let Some(oldest) = self
                .exact
                .iter()
                .min_by_key(|(_, e)| e.updated_at)
                .map(|(k, _)| k.clone())
            {
                self.exact.remove(&oldest);
            } else {
                break;
            }
        }
        while self.template.len() > MAX_SESSION_RULES {
            if let Some(oldest) = self
                .template
                .iter()
                .min_by_key(|(_, e)| e.updated_at)
                .map(|(k, _)| k.clone())
            {
                self.template.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// Record a verified dismissal of a benign alert popup. Returns `true` if learned.
    pub(super) fn record_dismissal(
        &mut self,
        summary: &DialogSummary,
        action: DialogAutoAction,
        now_secs: u64,
    ) -> bool {
        if !is_auto_learnable(summary) {
            return false;
        }
        self.prune_expired(now_secs);

        let exact_key = build_fingerprint(summary, false);
        if let Some(entry) = self.exact.get_mut(&exact_key) {
            entry.action = action.clone();
            entry.confirmations = entry.confirmations.saturating_add(1);
            entry.updated_at = now_secs;
        } else {
            self.next_id += 1;
            let id = format!("session-exact-{}", self.next_id);
            self.exact.insert(
                exact_key.clone(),
                LearnedEntry {
                    id,
                    action: action.clone(),
                    confirmations: 1,
                    auto_hits: 0,
                    updated_at: now_secs,
                    sample_app: summary.app.clone(),
                    sample_title: summary.title.clone(),
                    sample_body: summary.body.chars().take(120).collect(),
                },
            );
        }

        let tpl_key = build_fingerprint(summary, true);
        if tpl_key != exact_key && !tpl_key.body.is_empty() {
            if let Some(entry) = self.template.get_mut(&tpl_key) {
                if entry.action == action {
                    entry.confirmations = entry.confirmations.saturating_add(1);
                } else {
                    // Conflicting action for the same template -> reset counter
                    // instead of promoting an ambiguous choice.
                    entry.action = action;
                    entry.confirmations = 1;
                }
                entry.updated_at = now_secs;
            } else {
                self.next_id += 1;
                let id = format!("session-tpl-{}", self.next_id);
                self.template.insert(
                    tpl_key,
                    LearnedEntry {
                        id,
                        action,
                        confirmations: 1,
                        auto_hits: 0,
                        updated_at: now_secs,
                        sample_app: summary.app.clone(),
                        sample_title: summary.title.clone(),
                        sample_body: summary.body.chars().take(120).collect(),
                    },
                );
            }
        }
        true
    }

    /// Match a live popup against session-learned rules (re-checks safety every time).
    pub(super) fn lookup(
        &mut self,
        summary: &DialogSummary,
        now_secs: u64,
    ) -> Option<(String, &'static str, DialogAutoAction)> {
        if !is_auto_learnable(summary) {
            return None;
        }
        self.prune_expired(now_secs);

        let exact_key = build_fingerprint(summary, false);
        if let Some(entry) = self.exact.get_mut(&exact_key) {
            entry.auto_hits = entry.auto_hits.saturating_add(1);
            entry.updated_at = now_secs;
            return Some((entry.id.clone(), "session_exact", entry.action.clone()));
        }

        let tpl_key = build_fingerprint(summary, true);
        if let Some(entry) = self.template.get_mut(&tpl_key) {
            if entry.confirmations >= TEMPLATE_PROMOTION_THRESHOLD {
                entry.auto_hits = entry.auto_hits.saturating_add(1);
                entry.updated_at = now_secs;
                return Some((entry.id.clone(), "session_template", entry.action.clone()));
            }
        }
        None
    }

    pub(super) fn invalidate(&mut self, summary: &DialogSummary) {
        self.exact.remove(&build_fingerprint(summary, false));
        self.template.remove(&build_fingerprint(summary, true));
    }

    pub(super) fn list_json(&mut self, now_secs: u64) -> Vec<Value> {
        self.prune_expired(now_secs);
        let mut out = Vec::new();
        for e in self.exact.values() {
            out.push(json!({
                "id": e.id,
                "source": "session_exact",
                "app": e.sample_app,
                "title": e.sample_title,
                "body": e.sample_body,
                "action": e.action,
                "confirmations": e.confirmations,
                "auto_hits": e.auto_hits,
            }));
        }
        for e in self.template.values() {
            out.push(json!({
                "id": e.id,
                "source": "session_template",
                "active": e.confirmations >= TEMPLATE_PROMOTION_THRESHOLD,
                "app": e.sample_app,
                "title": e.sample_title,
                "body": e.sample_body,
                "action": e.action,
                "confirmations": e.confirmations,
                "auto_hits": e.auto_hits,
            }));
        }
        out
    }

    pub(super) fn clear(&mut self) -> usize {
        let n = self.exact.len() + self.template.len();
        self.exact.clear();
        self.template.clear();
        n
    }
}

static SESSION_MEMORY: OnceLock<Mutex<SessionDialogMemory>> = OnceLock::new();

fn session_memory() -> &'static Mutex<SessionDialogMemory> {
    SESSION_MEMORY.get_or_init(|| Mutex::new(SessionDialogMemory::default()))
}

pub(super) fn session_memory_is_empty() -> bool {
    let now = now_unix_secs();
    session_memory()
        .lock()
        .map(|g| g.is_empty(now))
        .unwrap_or(true)
}

pub(super) fn list_session_dialog_rules() -> Vec<Value> {
    let now = now_unix_secs();
    session_memory()
        .lock()
        .map(|mut g| g.list_json(now))
        .unwrap_or_default()
}

pub(super) fn clear_session_dialog_rules() -> usize {
    session_memory().lock().map(|mut g| g.clear()).unwrap_or(0)
}

#[cfg(test)]
pub(super) fn reset_session_memory_for_tests() {
    let _ = clear_session_dialog_rules();
}

/// Whether a keyboard shortcut is a benign modal-dialog dismissal key eligible
/// for automatic session learning.
pub(super) fn is_safe_dismissal_key(combo: &str) -> bool {
    matches!(
        combo.trim().to_ascii_lowercase().as_str(),
        "return"
            | "enter"
            | "escape"
            | "esc"
            | "space"
            | "alt+y"
            | "alt+n"
            | "alt+o"
            | "alt+c"
            | "alt+i"
            | "y"
            | "n"
    )
}

/// Inspect a candidate popup window via a fast shallow UIA/AT-SPI snapshot.
pub(super) fn inspect_popup_window(win: &cua_io::WindowInfo) -> Option<DialogSummary> {
    if win.minimized || win.width <= 1 || win.height <= 1 {
        return None;
    }
    let snap =
        cua_engine_access::snapshot_window(win.id, &win.app, &win.title, win.pid, 60, 6).ok()?;
    Some(extract_dialog_summary(win, &snap))
}

/// Detect an active modal/child dialog owned by `main_win.pid` (or the foreground
/// popup of a multi-window process when `main_win` is `None`).
pub(super) fn find_active_dialog(main_win: Option<&cua_io::WindowInfo>) -> Option<DialogSummary> {
    if let Some(mw) = main_win {
        let popups = cua_io::related_windows(mw.pid, mw.id, 12).ok()?;
        for win in popups.iter().take(4) {
            if let Some(summary) = inspect_popup_window(win) {
                if !summary.buttons.is_empty() || summary.focused {
                    return Some(summary);
                }
            }
        }
        return None;
    }

    let fg = cua_io::foreground_window()?;
    // Only treat the foreground window as a popup dialog when its process owns
    // at least one other visible window (the main application window behind it).
    let siblings = cua_io::related_windows(fg.pid, fg.id, 2).ok()?;
    if siblings.is_empty() {
        return None;
    }
    let summary = inspect_popup_window(&fg)?;
    (!summary.buttons.is_empty()).then_some(summary)
}

/// Capture an active benign popup before executing a desktop dismissal action.
pub(super) fn capture_pre_action_dialog(
    tool: &str,
    args: &Value,
    main_win: Option<&cua_io::WindowInfo>,
) -> Option<(DialogSummary, Option<DialogAutoAction>)> {
    if !matches!(
        tool,
        "key" | "click" | "invoke_element" | "invoke_control" | "if_dialog" | "confirm_dialog"
    ) {
        return None;
    }
    let resolved_main;
    let effective_main = match main_win {
        Some(w) => Some(w),
        None => {
            resolved_main = args
                .get("window")
                .filter(|v| !v.is_null())
                .and_then(|v| resolve_window_arg(v).ok());
            resolved_main.as_ref()
        }
    };
    let summary = find_active_dialog(effective_main)?;
    if !is_auto_learnable(&summary) {
        return None;
    }
    let inferred = infer_dismissal_action(tool, args, &summary);
    Some((summary, inferred))
}

/// Infer a deterministic, coordinate-free `DialogAutoAction` from the MCP call
/// that dismissed `pre_dialog`.
pub(super) fn infer_dismissal_action(
    tool: &str,
    args: &Value,
    pre_dialog: &DialogSummary,
) -> Option<DialogAutoAction> {
    match tool {
        "key" => {
            let combo = args["combo"].as_str()?.trim();
            is_safe_dismissal_key(combo).then(|| DialogAutoAction::Key {
                combo: combo.to_string(),
            })
        }
        "if_dialog" | "confirm_dialog" => {
            if let Some(sel) = args["selector"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(DialogAutoAction::ClickSelector {
                    selector: sel.to_string(),
                });
            }
            let combo = args["combo"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Return");
            is_safe_dismissal_key(combo).then(|| DialogAutoAction::Key {
                combo: combo.to_string(),
            })
        }
        "invoke_control" => {
            let target_name = args["target"]["name"]
                .as_str()
                .or_else(|| args["name"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let matched = pre_dialog
                .buttons
                .iter()
                .find(|b| b.eq_ignore_ascii_case(target_name))?;
            Some(DialogAutoAction::ClickSelector {
                selector: format!("role:Button && name:{matched}"),
            })
        }
        "click" | "invoke_element" => {
            // If clicking/invoking by observation_id + element_index on the popup's
            // own button, resolve the exact button name from the stored observation.
            let obs_id = args["observation_id"].as_str()?;
            let idx = args["element_index"]
                .as_u64()
                .or_else(|| args["index"].as_u64())? as usize;
            let obs = crate::observations::get(obs_id)?;
            let node = obs.nodes.iter().find(|n| n.index == idx)?;
            let node_win = obs
                .nodes
                .iter()
                .position(|n| n.index == idx)
                .and_then(|pos| obs.node_windows.get(pos).copied());
            if node_win != Some(pre_dialog.window_id) || node.control_type != "Button" {
                return None;
            }
            let clean = sanitize_untrusted_line(&node.name);
            if clean.is_empty() || is_window_chrome_button(&clean) {
                return None;
            }
            Some(DialogAutoAction::ClickSelector {
                selector: format!("role:Button && name:{clean}"),
            })
        }
        _ => None,
    }
}

/// If `pre_dialog` closed (or transitioned to a different popup) after the action,
/// record its dismissal action in `SessionDialogMemory`.
pub(super) async fn learn_if_dialog_dismissed(
    pre_dialog: &DialogSummary,
    inferred_action: Option<DialogAutoAction>,
    main_win: Option<&cua_io::WindowInfo>,
) -> bool {
    let Some(action) = inferred_action else {
        return false;
    };
    if !is_auto_learnable(pre_dialog) {
        return false;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    let still_same = is_exact_dialog_still_open(pre_dialog, main_win);
    if still_same {
        return false;
    }
    let now = now_unix_secs();
    session_memory()
        .lock()
        .map(|mut g| g.record_dismissal(pre_dialog, action, now))
        .unwrap_or(false)
}

fn is_exact_dialog_still_open(
    target: &DialogSummary,
    main_win: Option<&cua_io::WindowInfo>,
) -> bool {
    let current = match main_win {
        Some(mw) => {
            let Ok(popups) = cua_io::related_windows(mw.pid, mw.id, 12) else {
                return false;
            };
            popups.into_iter().find(|w| w.id == target.window_id)
        }
        None => cua_io::foreground_window().filter(|w| w.id == target.window_id),
    };
    let Some(win) = current else {
        return false;
    };
    let Some(after) = inspect_popup_window(&win) else {
        return false;
    };
    after.title.eq_ignore_ascii_case(&target.title)
        && normalize_exact_body(&after.body) == normalize_exact_body(&target.body)
}

fn rule_matches_app_and_title(
    rule: &DialogRule,
    app: &str,
    clean_title: &str,
    now_secs: u64,
) -> bool {
    if rule.is_expired_at(now_secs) {
        return false;
    }
    let needle = rule.title_contains.trim().to_ascii_lowercase();
    if needle.is_empty() || !clean_title.to_ascii_lowercase().contains(&needle) {
        return false;
    }
    app_key_candidates(app)
        .iter()
        .any(|cand| cand == &normalize_app_key(&rule.app))
}

fn select_explicit_rule<'a>(
    rules: &'a [DialogRule],
    app: &str,
    title: &str,
    body: &str,
    now_secs: u64,
) -> std::result::Result<Option<&'a DialogRule>, &'static str> {
    if is_forbidden_app(app, title) {
        return Err("forbidden_app");
    }
    if is_high_risk_dialog(title, body) {
        return Err("high_risk_dialog");
    }
    Ok(rules.iter().find(|r| r.matches(app, title, body, now_secs)))
}

async fn execute_dialog_action(
    popup_id: u32,
    popup_focused: bool,
    action: &DialogAutoAction,
    background_preferred: bool,
) -> Option<String> {
    scope_dialog_guard(async move {
        match action {
            DialogAutoAction::ClickSelector { selector } => {
                let Ok(SemanticSelector::DesktopTarget(t)) = parse_semantic_selector(selector)
                else {
                    return None;
                };
                let res = super::tools_desktop::handle_desktop_tool(
                    "invoke_control",
                    &json!({
                        "window": popup_id,
                        "target": target_to_json(&t),
                        "background_preferred": background_preferred,
                    }),
                )
                .await;
                if res["isError"].as_bool().unwrap_or(false) {
                    None
                } else {
                    Some(format!("invoke:{selector}"))
                }
            }
            DialogAutoAction::Key { combo } => {
                if !popup_focused {
                    let _ = cua_engine_access::focus_window(popup_id);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                let res =
                    super::tools_desktop::handle_desktop_tool("key", &json!({ "combo": combo }))
                        .await;
                if res["isError"].as_bool().unwrap_or(false) {
                    None
                } else {
                    Some(format!("key:{combo}"))
                }
            }
        }
    })
    .await
}

/// Drain up to `max_consecutive` matching benign dialogs (inline rules,
/// persistent `data/dialog-rules.json`, and in-session `SessionDialogMemory`).
///
/// Zero-cost fast path when no explicit rules and no learned session entries exist.
pub(super) async fn drain_matching_dialogs(
    window: Option<&Value>,
    inline_rules: &[DialogRule],
    use_store: bool,
    use_session_memory: bool,
    background_preferred: bool,
    initial_wait_ms: u64,
    max_consecutive: usize,
) -> Vec<Value> {
    let mut explicit_rules = inline_rules.to_vec();
    if use_store {
        if let Ok(persisted) = DialogRuleStore::open_default().list() {
            explicit_rules.extend(persisted);
        }
    }
    let has_session = use_session_memory && !session_memory_is_empty();
    if explicit_rules.is_empty() && !has_session {
        return Vec::new();
    }

    let resolved_main = window.and_then(|w| resolve_window_arg(w).ok());
    let main_ref = resolved_main.as_ref();

    let mut report: Vec<Value> = Vec::new();
    let cap = max_consecutive.clamp(1, MAX_CONSECUTIVE_AUTO_DIALOGS);

    for attempt in 0..cap {
        let mut candidate = find_active_dialog(main_ref);
        if candidate.is_none() {
            if attempt == 0 && initial_wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(initial_wait_ms)).await;
                candidate = find_active_dialog(main_ref);
            } else if attempt > 0 {
                // After dismissing popup #k, poll briefly for consecutive popups.
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_millis(55)).await;
                    candidate = find_active_dialog(main_ref);
                    if candidate.is_some() {
                        break;
                    }
                }
            }
        }

        let Some(summary) = candidate else {
            break;
        };

        let now_secs = now_unix_secs();

        // 1. Check explicit inline + persistent rules first.
        let mut matched: Option<(String, &'static str, DialogAutoAction)> = None;
        if !explicit_rules.is_empty() {
            let title_hit = explicit_rules
                .iter()
                .any(|r| rule_matches_app_and_title(r, &summary.app, &summary.title, now_secs));
            if title_hit {
                match select_explicit_rule(
                    &explicit_rules,
                    &summary.app,
                    &summary.title,
                    &summary.body,
                    now_secs,
                ) {
                    Ok(Some(rule)) => {
                        let source = if inline_rules.iter().any(|r| r.id == rule.id) {
                            "inline"
                        } else {
                            "store"
                        };
                        matched = Some((rule.id.clone(), source, rule.action.clone()));
                    }
                    Ok(None) => {}
                    Err(reason) => {
                        report.push(json!({
                            "handled": false,
                            "blocked": true,
                            "reason": reason,
                            "dialog_title": summary.title,
                        }));
                        break;
                    }
                }
            }
        }

        // 2. Fall back to in-session learned benign dialog memory.
        if matched.is_none() && use_session_memory {
            if summary.high_risk {
                break;
            }
            if let Ok(mut mem) = session_memory().lock() {
                matched = mem.lookup(&summary, now_secs);
            }
        }

        let Some((rule_id, source, action)) = matched else {
            break;
        };

        let Some(action_desc) = execute_dialog_action(
            summary.window_id,
            summary.focused,
            &action,
            background_preferred,
        )
        .await
        else {
            if source.starts_with("session_") {
                if let Ok(mut mem) = session_memory().lock() {
                    mem.invalidate(&summary);
                }
            }
            break;
        };

        // Anti-loop verification: confirm the dismissed dialog actually closed
        // or updated its content before continuing the drain loop.
        tokio::time::sleep(Duration::from_millis(65)).await;
        if is_exact_dialog_still_open(&summary, main_ref) {
            if source.starts_with("session_") {
                if let Ok(mut mem) = session_memory().lock() {
                    mem.invalidate(&summary);
                }
            }
            report.push(json!({
                "handled": false,
                "did_not_close": true,
                "rule_id": rule_id,
                "source": source,
                "dialog_title": summary.title,
                "action": action_desc,
            }));
            break;
        }

        report.push(json!({
            "handled": true,
            "rule_id": rule_id,
            "source": source,
            "dialog_title": summary.title,
            "action": action_desc,
        }));
    }

    report
}

/// Resolve window hint from arbitrary standalone desktop tool arguments.
pub(super) fn window_hint_from_args(args: &Value) -> Option<Value> {
    if let Some(w) = args.get("window").filter(|v| !v.is_null()) {
        return Some(w.clone());
    }
    if let Some(obs_id) = args["observation_id"].as_str() {
        if let Some(obs) = crate::observations::get(obs_id) {
            return Some(json!(obs.window_id));
        }
    }
    window_arg_id(&args["window"]).map(|id| json!(id))
}

/// MCP handler for `human(action="dialog_rules")` — list, add, remove persistent
/// `data/dialog-rules.json` rules or inspect/clear in-session learned dialog rules.
pub(super) fn handle_dialog_rules_tool(args: &Value) -> Value {
    use super::protocol::{tool_err, tool_ok};

    let sub = args["op"]
        .as_str()
        .or_else(|| args["sub_action"].as_str())
        .unwrap_or("list")
        .trim()
        .to_ascii_lowercase();
    let store = DialogRuleStore::open_default();

    let src = args.get("rule").filter(|v| v.is_object()).unwrap_or(args);
    let field_str = |k: &str| {
        src.get(k)
            .and_then(Value::as_str)
            .or_else(|| args.get(k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let field_u64 = |k: &str| {
        src.get(k)
            .and_then(Value::as_u64)
            .or_else(|| args.get(k).and_then(Value::as_u64))
    };

    match sub.as_str() {
        "list" => {
            let persisted = store.list().unwrap_or_default();
            let session = list_session_dialog_rules();
            tool_ok(json!({
                "ok": true,
                "op": "list",
                "persisted_count": persisted.len(),
                "persisted_rules": persisted,
                "session_count": session.len(),
                "session_rules": session,
                "store_path": store.path().display().to_string(),
            }))
        }
        "add" => {
            let Some(app) = field_str("app") else {
                return tool_err("`dialog_rules` add requires non-empty `app`");
            };
            let Some(title_contains) = field_str("title_contains") else {
                return tool_err("`dialog_rules` add requires non-empty `title_contains`");
            };
            let id = field_str("id")
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}-{}", normalize_app_key(app), now_unix_secs()));
            let text_contains = field_str("text_contains");
            let selector = field_str("selector");
            let combo = field_str("combo");
            let action = match (selector, combo) {
                (Some(_), Some(_)) => {
                    return tool_err("pass either `selector` or `combo`, not both")
                }
                (Some(sel), None) => {
                    if let Err(e) = parse_semantic_selector(sel) {
                        return tool_err(format!("invalid selector `{sel}`: {e}"));
                    }
                    DialogAutoAction::ClickSelector {
                        selector: sel.to_string(),
                    }
                }
                (None, c) => DialogAutoAction::Key {
                    combo: c.unwrap_or("Return").to_string(),
                },
            };
            let ttl_secs = field_u64("ttl_secs");
            match store.add_rule(&id, app, title_contains, text_contains, action, ttl_secs) {
                Ok(rule) => tool_ok(json!({
                    "ok": true,
                    "op": "add",
                    "rule": rule,
                    "store_path": store.path().display().to_string(),
                })),
                Err(e) => tool_err(e),
            }
        }
        "remove" => {
            let Some(id) = field_str("id") else {
                return tool_err("`dialog_rules` remove requires `id`");
            };
            match store.remove_rule(id) {
                Ok(removed) => {
                    tool_ok(json!({ "ok": true, "op": "remove", "id": id, "removed": removed }))
                }
                Err(e) => tool_err(e),
            }
        }
        "clear_session" | "clear" => {
            let cleared = clear_session_dialog_rules();
            tool_ok(json!({ "ok": true, "op": "clear_session", "cleared": cleared }))
        }
        other => tool_err(format!(
            "unknown dialog_rules op `{other}` (expected list, add, remove, or clear_session)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dialog(
        app: &str,
        title: &str,
        body: &str,
        buttons: &[&str],
        editable: bool,
    ) -> DialogSummary {
        let high_risk = is_forbidden_app(app, title) || is_high_risk_dialog(title, body);
        DialogSummary {
            window_id: 9001,
            pid: 42,
            app: app.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            buttons: buttons.iter().map(|s| s.to_string()).collect(),
            has_editable_fields: editable,
            high_risk,
            focused: true,
        }
    }

    #[test]
    fn exact_benign_dialog_learns_on_first_dismissal_and_matches_repeat() {
        let mut mem = SessionDialogMemory::default();
        let d = sample_dialog(
            "EPLAN.exe",
            "提示",
            "找不到符号宏，是否继续？",
            &["确定", "取消"],
            false,
        );
        let action = DialogAutoAction::Key {
            combo: "Return".into(),
        };
        assert!(mem.record_dismissal(&d, action.clone(), 1000));

        let hit = mem.lookup(&d, 1005).expect("exact repeat must match");
        assert_eq!(hit.1, "session_exact");
        assert_eq!(hit.2, action);
    }

    #[test]
    fn template_dialog_promotes_only_after_two_consistent_dismissals() {
        let mut mem = SessionDialogMemory::default();
        let d1 = sample_dialog("EPLAN.exe", "消息", "器件 #12 连接已更新", &["确定"], false);
        let d2 = sample_dialog("EPLAN.exe", "消息", "器件 #13 连接已更新", &["确定"], false);
        let d3 = sample_dialog("EPLAN.exe", "消息", "器件 #14 连接已更新", &["确定"], false);
        let action = DialogAutoAction::Key {
            combo: "Return".into(),
        };

        assert!(mem.record_dismissal(&d1, action.clone(), 1000));
        // After 1 dismissal, exact d1 matches but varying d2 does NOT match yet.
        assert!(mem.lookup(&d1, 1001).is_some());
        assert!(mem.lookup(&d2, 1001).is_none());

        // After 2nd consistent dismissal on d2, template promotes and d3 auto-matches!
        assert!(mem.record_dismissal(&d2, action.clone(), 1002));
        let hit = mem.lookup(&d3, 1003).expect("template should match d3");
        assert_eq!(hit.1, "session_template");
        assert_eq!(hit.2, action);
    }

    #[test]
    fn template_conflict_resets_promotion_counter() {
        let mut mem = SessionDialogMemory::default();
        let d1 = sample_dialog("App.exe", "提示", "替换项目 1？", &["是", "否"], false);
        let d2 = sample_dialog("App.exe", "提示", "替换项目 2？", &["是", "否"], false);
        let d3 = sample_dialog("App.exe", "提示", "替换项目 3？", &["是", "否"], false);

        assert!(mem.record_dismissal(
            &d1,
            DialogAutoAction::Key {
                combo: "Return".into()
            },
            1000
        ));
        assert!(mem.record_dismissal(
            &d2,
            DialogAutoAction::Key {
                combo: "Escape".into()
            },
            1001
        ));
        // Conflicting actions must NOT promote template for d3.
        assert!(mem.lookup(&d3, 1002).is_none());
    }

    #[test]
    fn high_risk_forbidden_and_editable_dialogs_are_never_auto_learned() {
        let mut mem = SessionDialogMemory::default();
        let action = DialogAutoAction::Key {
            combo: "Return".into(),
        };

        let destructive = sample_dialog("EPLAN.exe", "确认", "永久删除此项目？", &["确定"], false);
        assert!(!mem.record_dismissal(&destructive, action.clone(), 1000));
        assert!(mem.lookup(&destructive, 1001).is_none());

        let captcha = sample_dialog("Chrome.exe", "安全验证", "请输入验证码", &["确定"], false);
        assert!(!mem.record_dismissal(&captcha, action.clone(), 1000));

        let forbidden = sample_dialog("1Password.exe", "Unlock", "Vault ready", &["OK"], false);
        assert!(!mem.record_dismissal(&forbidden, action.clone(), 1000));

        let form_dialog = sample_dialog("EPLAN.exe", "另存为", "输入文件名", &["保存"], true);
        assert!(!mem.record_dismissal(&form_dialog, action, 1000));
    }

    #[test]
    fn invalidate_removes_stubborn_dialog_entry() {
        let mut mem = SessionDialogMemory::default();
        let d = sample_dialog("SMART.exe", "提示", "编译完成", &["确定"], false);
        let action = DialogAutoAction::Key {
            combo: "Return".into(),
        };
        assert!(mem.record_dismissal(&d, action, 1000));
        assert!(mem.lookup(&d, 1001).is_some());
        mem.invalidate(&d);
        assert!(mem.lookup(&d, 1002).is_none());
    }

    #[test]
    fn normalize_template_masks_quotes_and_numbers_without_losing_keywords() {
        assert_eq!(
            normalize_template_body("器件 \"KM12\" 在第 3 页重复"),
            "器件 \"{#}\" 在第 {#} 页重复"
        );
        assert_eq!(
            normalize_template_body("Error 0x04A2 at line 88"),
            "error {#} at line {#}"
        );
    }

    #[test]
    fn extract_dialog_summary_collects_buttons_body_and_editable_flag() {
        let win = cua_io::WindowInfo {
            id: 55,
            pid: 10,
            app: "EPLAN.exe".into(),
            title: "EPLAN 提示".into(),
            x: 100,
            y: 100,
            width: 360,
            height: 180,
            minimized: false,
            focused: true,
        };
        let snap = cua_engine_access::UiSnapshot {
            nodes: vec![
                cua_engine_access::UiNode {
                    index: 1,
                    depth: 1,
                    control_type: "Text".into(),
                    name: "页码已存在，是否自动顺延？".into(),
                    automation_id: "65535".into(),
                    rect: (120, 140, 260, 24),
                    signature: "Text:65535".into(),
                    value: String::new(),
                    actions: vec![],
                    focused: false,
                    selected: false,
                    checked: None,
                },
                cua_engine_access::UiNode {
                    index: 2,
                    depth: 1,
                    control_type: "Button".into(),
                    name: "确定".into(),
                    automation_id: "1".into(),
                    rect: (180, 210, 75, 28),
                    signature: "Button:1".into(),
                    value: String::new(),
                    actions: vec!["Invoke".into()],
                    focused: true,
                    selected: false,
                    checked: None,
                },
                cua_engine_access::UiNode {
                    index: 3,
                    depth: 1,
                    control_type: "Button".into(),
                    name: "关闭".into(),
                    automation_id: "Close".into(),
                    rect: (430, 102, 24, 24),
                    signature: "Button:Close".into(),
                    value: String::new(),
                    actions: vec!["Invoke".into()],
                    focused: false,
                    selected: false,
                    checked: None,
                },
            ],
            truncated: false,
            unreadable: vec![],
        };
        let s = extract_dialog_summary(&win, &snap);
        assert_eq!(s.buttons, vec!["确定"]);
        assert_eq!(s.body, "页码已存在，是否自动顺延？");
        assert!(!s.has_editable_fields);
        assert!(!s.high_risk);
        assert!(is_auto_learnable(&s));
    }
}
