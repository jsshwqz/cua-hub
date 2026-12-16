//! Human demonstration -> semantic parameterized `run_flow` micro-skill compiler (`v0.2.4`).
//!
//! Bridges `cua_io::recorder` physical input sessions with `cua_engine_access` semantic
//! hit-testing and `skill_compiler::CompiledSkill`:
//! 1. Registers an off-hook `TargetResolver` that captures foreground `WindowInfo`,
//!    enforces `FORBIDDEN_APPS` / `HostGuard` isolation, and queries UIA `ElementFromPoint`
//!    / `GetFocusedElement` while menus and dialogs are still live on screen.
//! 2. Synthesizes resilient `run_flow` steps (`focus`, `click`, `set_value`, `type`,
//!    `key`, `scroll`) with semantic selectors (`role:... && id:...` / `role:... && name:...`),
//!    self-healing `anchor` metadata, and window-relative `rel_xy` coordinate fallbacks.
//! 3. Automatically extracts template parameters (`{{param}}` + `defaults`) from typed
//!    literal inputs while quarantining password-masked controls into `secret_env` placeholders.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Once;

use anyhow::{bail, Result};
use cua_core::MouseButton;
use cua_io::recorder::{RecordedSession, RecordedStep, RecordedTargetHint};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::skill_compiler::{self, CompiledSkill};

static REGISTER_RESOLVER_ONCE: Once = Once::new();

/// Summary returned when compiling a recorded human demonstration into a `run_flow` skill.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemoCompileReport {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
    pub raw_events: usize,
    pub dropped_forbidden: usize,
    pub steps: Vec<Value>,
    pub params: Vec<String>,
    pub defaults: HashMap<String, String>,
    pub secret_placeholders: Vec<String>,
}

/// Install the live off-hook window + accessibility resolver into `cua_io::recorder` (idempotent).
pub fn ensure_resolver_registered() {
    REGISTER_RESOLVER_ONCE.call_once(|| {
        let self_pid = std::process::id();
        let ancestors = cua_core::security::HostGuard::collect_ancestors(self_pid);
        cua_io::recorder::register_target_resolver(std::sync::Arc::new(move |point| {
            resolve_live_target(self_pid, &ancestors, point)
        }));
    });
}

fn resolve_live_target(
    self_pid: u32,
    ancestors: &[u32],
    point: Option<(i32, i32)>,
) -> Option<RecordedTargetHint> {
    let windows = cua_io::list_windows(None, false).unwrap_or_default();
    let matched_win = match point {
        Some((x, y)) => windows
            .iter()
            .filter(|w| !w.minimized && w.width > 0 && w.height > 0)
            .find(|w| {
                let right = w.x.saturating_add(w.width as i32);
                let bottom = w.y.saturating_add(w.height as i32);
                w.focused && x >= w.x && x < right && y >= w.y && y < bottom
            })
            .or_else(|| {
                windows
                    .iter()
                    .filter(|w| !w.minimized && w.width > 0 && w.height > 0)
                    .find(|w| {
                        let right = w.x.saturating_add(w.width as i32);
                        let bottom = w.y.saturating_add(w.height as i32);
                        x >= w.x && x < right && y >= w.y && y < bottom
                    })
            }),
        None => windows.iter().find(|w| w.focused),
    };

    let mut hint = RecordedTargetHint::default();
    if let Some(win) = matched_win {
        hint.window_id = Some(win.id);
        hint.app = win.app.clone();
        hint.window_title = win.title.clone();
        hint.window_rect = Some((win.x, win.y, win.width, win.height));

        // Block recording inside password vaults, critical OS security surfaces, or our own host terminal.
        if cua_core::security::HostGuard::check_pid_with(
            win.pid, self_pid, ancestors, &win.app, &win.title,
        )
        .is_err()
        {
            hint.is_forbidden = true;
            return Some(hint);
        }
    }

    let win_ctx = matched_win.map(|w| (w.id, w.app.as_str(), w.title.as_str(), w.pid));
    let hit = match point {
        Some((x, y)) => cua_engine_access::node_at_point(x, y, win_ctx)
            .ok()
            .flatten(),
        None => cua_engine_access::focused_point_hit().ok().flatten(),
    };

    if let Some(h) = hit {
        hint.control_type = h.node.control_type;
        hint.name = h.node.name;
        hint.automation_id = h.node.automation_id;
        hint.container = h.container;
        if !h.node.value.is_empty() {
            hint.current_value = Some(h.node.value);
        }
        hint.is_password = h.is_password;
    }

    if hint.window_id.is_none() && hint.control_type.is_empty() && hint.name.is_empty() {
        None
    } else {
        Some(hint)
    }
}

/// Returns `true` when `automation_id` looks authored/stable rather than a dynamic framework id.
pub fn is_stable_automation_id(id: &str) -> bool {
    let s = id.trim();
    if s.is_empty() || s.len() > 64 || s.contains("&&") {
        return false;
    }
    // Pure integers ("1024", "42") or dynamic React/Radix/Ember/UUID tokens drift across runs.
    if s.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("radix-")
        || lower.starts_with("headlessui-")
        || lower.starts_with("mui-")
        || (lower.starts_with("ember") && lower[5..].chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    // Skip standard 36-char UUIDs or >=16-char pure hex hashes.
    let hex_chars = s.chars().filter(|c| c.is_ascii_hexdigit()).count();
    !((s.len() == 36 && s.chars().filter(|&c| c == '-').count() == 4)
        || (s.len() >= 16 && s.chars().all(|c| c.is_ascii_hexdigit()))
        || (s.len() >= 24 && hex_chars * 10 >= s.len() * 8))
}

fn sanitize_clause(raw: &str) -> String {
    raw.replace("&&", " ")
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(72)
        .collect()
}

/// Build a `run_flow` semantic selector string from a [`RecordedTargetHint`].
pub fn synthesize_selector(target: &RecordedTargetHint) -> Option<String> {
    let role = sanitize_clause(&target.control_type);
    let name = sanitize_clause(&target.name);
    let has_role = !role.is_empty() && !matches!(role.as_str(), "Unknown" | "Window");

    if is_stable_automation_id(&target.automation_id) {
        let id = target.automation_id.trim();
        return Some(if has_role {
            format!("role:{role} && id:{id}")
        } else {
            format!("id:{id}")
        });
    }

    if !name.is_empty() {
        let mut parts = Vec::with_capacity(3);
        if has_role {
            parts.push(format!("role:{role}"));
        }
        parts.push(format!("name:{name}"));
        if let Some(ref c) = target.container {
            let clean_c = sanitize_clause(c);
            if !clean_c.is_empty() && clean_c != name {
                parts.push(format!("container:{clean_c}"));
            }
        }
        return Some(parts.join(" && "));
    }

    None
}

fn build_anchor_json(target: &RecordedTargetHint) -> Option<Value> {
    if target.control_type.is_empty() && target.name.is_empty() && target.automation_id.is_empty() {
        return None;
    }
    let mut map = serde_json::Map::new();
    if !target.control_type.is_empty() {
        map.insert("role".into(), json!(target.control_type));
    }
    if !target.name.is_empty() {
        map.insert("name".into(), json!(sanitize_clause(&target.name)));
    }
    if !target.automation_id.is_empty() {
        map.insert("automation_id".into(), json!(target.automation_id));
    }
    if let Some(ref c) = target.container {
        if !c.trim().is_empty() {
            map.insert("container".into(), json!(sanitize_clause(c)));
        }
    }
    Some(Value::Object(map))
}

fn window_selector_for(target: &RecordedTargetHint) -> Option<String> {
    let app = target.app.trim();
    if !app.is_empty() {
        return Some(app.to_string());
    }
    let title = sanitize_clause(&target.window_title);
    if !title.is_empty() {
        return Some(title);
    }
    None
}

fn window_relative_xy(target: &RecordedTargetHint, x: i32, y: i32) -> Option<(i32, i32)> {
    let (wx, wy, ww, wh) = target.window_rect?;
    if ww == 0 || wh == 0 {
        return None;
    }
    let rx = x.saturating_sub(wx);
    let ry = y.saturating_sub(wy);
    if rx >= 0 && rx < ww as i32 && ry >= 0 && ry < wh as i32 {
        Some((rx, ry))
    } else {
        None
    }
}

fn is_editable_role(role: &str) -> bool {
    matches!(
        role,
        "Edit" | "ComboBox" | "Document" | "Entry" | "Text" | "SearchBox"
    )
}

fn same_target_identity(a: Option<&RecordedTargetHint>, b: Option<&RecordedTargetHint>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if a.window_id.is_some() && b.window_id.is_some() && a.window_id != b.window_id {
        return false;
    }
    if !a.automation_id.is_empty() && a.automation_id == b.automation_id {
        return true;
    }
    !a.name.is_empty() && a.name == b.name && a.control_type == b.control_type
}

fn slugify_param_name(
    hint: Option<&RecordedTargetHint>,
    index: usize,
    used: &BTreeSet<String>,
) -> String {
    let raw = hint
        .and_then(|h| {
            if is_stable_automation_id(&h.automation_id) {
                Some(h.automation_id.as_str())
            } else if !h.name.trim().is_empty() {
                Some(h.name.as_str())
            } else {
                None
            }
        })
        .unwrap_or("");

    let mut slug = String::new();
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && !slug.is_empty() && !prev_underscore {
                slug.push('_');
            }
            slug.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !slug.is_empty() && !prev_underscore {
            slug.push('_');
            prev_underscore = true;
        }
    }
    let base = slug.trim_matches('_').chars().take(28).collect::<String>();
    let base = if base.is_empty() || base.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("input_{index}")
    } else {
        base
    };

    if !used.contains(&base) {
        return base;
    }
    for n in 2..100 {
        let candidate = format!("{base}_{n}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    format!("input_{index}")
}

/// Compile a [`RecordedSession`] into semantic `run_flow` JSON steps and optionally
/// persist a parameterized [`CompiledSkill`] under `data/skills/<name>.json`.
pub fn compile_recorded_session(
    session: &RecordedSession,
    skill_name: Option<&str>,
    description: &str,
    explicit_params: &[(String, String)],
    auto_parameterize: bool,
) -> Result<DemoCompileReport> {
    if session.steps.is_empty() {
        bail!(
            "recorded session `{}` captured 0 actionable steps (perform mouse clicks or typing before stopping)",
            session.session_id
        );
    }

    let mut flow_steps: Vec<Value> = Vec::new();
    let mut last_window: Option<String> = None;
    let mut used_params: BTreeSet<String> =
        explicit_params.iter().map(|(k, _)| k.clone()).collect();
    let mut defaults: HashMap<String, String> = HashMap::new();
    let mut secret_placeholders: Vec<String> = Vec::new();
    let mut auto_idx = 1usize;

    let mut i = 0usize;
    while i < session.steps.len() {
        let step = &session.steps[i];

        // Collapse `Click(Edit) -> TypeText` on the exact same editable control into a single `set_value`/`type` step.
        if let RecordedStep::Click {
            x,
            y,
            button: MouseButton::Left,
            double: false,
            target: click_target,
            ..
        } = step
        {
            if let Some(RecordedStep::TypeText {
                text,
                is_secret,
                submit,
                target: type_target,
                ..
            }) = session.steps.get(i + 1)
            {
                let merged_target = type_target.as_ref().or(click_target.as_ref());
                let editable = click_target
                    .as_ref()
                    .is_some_and(|t| is_editable_role(&t.control_type))
                    || same_target_identity(click_target.as_ref(), type_target.as_ref());
                if editable {
                    emit_window_switch(&mut flow_steps, &mut last_window, merged_target);
                    emit_type_step(
                        &mut flow_steps,
                        text,
                        *is_secret,
                        *submit,
                        merged_target,
                        Some((*x, *y)),
                        explicit_params,
                        auto_parameterize,
                        &mut auto_idx,
                        &mut used_params,
                        &mut defaults,
                        &mut secret_placeholders,
                    );
                    i += 2;
                    continue;
                }
            }
        }

        match step {
            RecordedStep::Click {
                x,
                y,
                button,
                double,
                target,
                ..
            } => {
                emit_window_switch(&mut flow_steps, &mut last_window, target.as_ref());
                let mut obj = serde_json::Map::new();
                let is_plain_left = *button == MouseButton::Left && !*double;
                if let Some(t) = target.as_ref() {
                    if let Some(win) = window_selector_for(t) {
                        obj.insert("window".into(), json!(win));
                    }
                    if is_plain_left {
                        if let Some(sel) = synthesize_selector(t) {
                            obj.insert("op".into(), json!("click"));
                            obj.insert("selector".into(), json!(sel));
                            if let Some(anchor) = build_anchor_json(t) {
                                obj.insert("anchor".into(), anchor);
                            }
                            if let Some((rx, ry)) = window_relative_xy(t, *x, *y) {
                                obj.insert("rel_xy".into(), json!([rx, ry]));
                            }
                            obj.insert("fallback_xy".into(), json!([*x, *y]));
                            flow_steps.push(Value::Object(obj));
                            i += 1;
                            continue;
                        }
                    }
                    if let Some((rx, ry)) = window_relative_xy(t, *x, *y) {
                        obj.insert("rel_xy".into(), json!([rx, ry]));
                    }
                }
                obj.insert("op".into(), json!("click"));
                obj.insert("x".into(), json!(*x));
                obj.insert("y".into(), json!(*y));
                if *button == MouseButton::Right {
                    obj.insert("right".into(), json!(true));
                }
                if *double {
                    obj.insert("double".into(), json!(true));
                }
                flow_steps.push(Value::Object(obj));
            }
            RecordedStep::TypeText {
                text,
                is_secret,
                submit,
                target,
                ..
            } => {
                emit_window_switch(&mut flow_steps, &mut last_window, target.as_ref());
                emit_type_step(
                    &mut flow_steps,
                    text,
                    *is_secret,
                    *submit,
                    target.as_ref(),
                    None,
                    explicit_params,
                    auto_parameterize,
                    &mut auto_idx,
                    &mut used_params,
                    &mut defaults,
                    &mut secret_placeholders,
                );
            }
            RecordedStep::KeyCombo { combo, target, .. } => {
                emit_window_switch(&mut flow_steps, &mut last_window, target.as_ref());
                flow_steps.push(json!({
                    "op": "key",
                    "combo": combo,
                }));
            }
            RecordedStep::Scroll {
                x,
                y,
                clicks_y,
                target,
                ..
            } => {
                emit_window_switch(&mut flow_steps, &mut last_window, target.as_ref());
                if *clicks_y != 0 {
                    let mut obj = serde_json::Map::new();
                    obj.insert("op".into(), json!("scroll"));
                    obj.insert("x".into(), json!(*x));
                    obj.insert("y".into(), json!(*y));
                    obj.insert("dy".into(), json!(*clicks_y));
                    if let Some(t) = target.as_ref() {
                        if let Some(win) = window_selector_for(t) {
                            obj.insert("window".into(), json!(win));
                        }
                    }
                    flow_steps.push(Value::Object(obj));
                }
            }
        }
        i += 1;
    }

    // Truncate or warn if > 30 steps? Keep up to MAX_FLOW_STEPS (30) per flow call or preserve all in skill.
    let saved_path = if let Some(name) = skill_name.map(str::trim).filter(|s| !s.is_empty()) {
        let desc = if description.trim().is_empty() {
            format!("Recorded human demonstration ({})", session.session_id)
        } else {
            description.trim().to_string()
        };
        let mut compiled: CompiledSkill =
            skill_compiler::compile_from_flow_steps(name, &desc, &flow_steps, explicit_params)?;
        compiled.source_run = format!("demo_recorder:{}", session.session_id);
        if let Some(app) = session.steps.iter().find_map(|step| {
            let target = match step {
                RecordedStep::Click { target, .. }
                | RecordedStep::TypeText { target, .. }
                | RecordedStep::KeyCombo { target, .. }
                | RecordedStep::Scroll { target, .. } => target.as_ref(),
            };
            target.and_then(|t| (!t.app.trim().is_empty()).then(|| t.app.clone()))
        }) {
            compiled.target_app = app;
        }
        compiled.defaults = defaults.clone();
        for k in defaults.keys() {
            if !compiled.params.contains(k) {
                compiled.params.push(k.clone());
            }
        }
        compiled.params.sort();
        let dir = skill_compiler::skills_dir();
        let path: PathBuf = skill_compiler::save_skill(&dir, &compiled)?;
        Some(path.display().to_string())
    } else {
        None
    };

    let mut final_params: Vec<String> = defaults.keys().cloned().collect();
    for (k, _) in explicit_params {
        if !final_params.contains(k) {
            final_params.push(k.clone());
        }
    }
    final_params.sort();

    Ok(DemoCompileReport {
        session_id: session.session_id.clone(),
        skill_name: skill_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        saved_path,
        raw_events: session.raw_events,
        dropped_forbidden: session.dropped_forbidden,
        steps: flow_steps,
        params: final_params,
        defaults,
        secret_placeholders,
    })
}

fn emit_window_switch(
    flow_steps: &mut Vec<Value>,
    last_window: &mut Option<String>,
    target: Option<&RecordedTargetHint>,
) {
    let Some(t) = target else {
        return;
    };
    let Some(win) = window_selector_for(t) else {
        return;
    };
    if last_window.as_deref() != Some(win.as_str()) {
        flow_steps.push(json!({
            "op": "focus",
            "window": win,
        }));
        *last_window = Some(win);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_type_step(
    flow_steps: &mut Vec<Value>,
    text: &str,
    is_secret: bool,
    submit: bool,
    target: Option<&RecordedTargetHint>,
    click_xy: Option<(i32, i32)>,
    explicit_params: &[(String, String)],
    auto_parameterize: bool,
    auto_idx: &mut usize,
    used_params: &mut BTreeSet<String>,
    defaults: &mut HashMap<String, String>,
    secret_placeholders: &mut Vec<String>,
) {
    let mut obj = serde_json::Map::new();
    let has_semantic_selector = if let Some(t) = target {
        if let Some(win) = window_selector_for(t) {
            obj.insert("window".into(), json!(win));
        }
        if let Some(sel) = synthesize_selector(t) {
            obj.insert("op".into(), json!("set_value"));
            obj.insert("selector".into(), json!(sel));
            if let Some(anchor) = build_anchor_json(t) {
                obj.insert("anchor".into(), anchor);
            }
            if let Some((cx, cy)) = click_xy {
                if let Some((rx, ry)) = window_relative_xy(t, cx, cy) {
                    obj.insert("rel_xy".into(), json!([rx, ry]));
                }
                obj.insert("fallback_xy".into(), json!([cx, cy]));
            }
            true
        } else {
            false
        }
    } else {
        false
    };

    if !has_semantic_selector {
        obj.insert("op".into(), json!("type"));
        if let Some((cx, cy)) = click_xy {
            let mut click_step = serde_json::Map::new();
            click_step.insert("op".into(), json!("click"));
            click_step.insert("x".into(), json!(cx));
            click_step.insert("y".into(), json!(cy));
            if let Some(t) = target {
                if let Some((rx, ry)) = window_relative_xy(t, cx, cy) {
                    click_step.insert("rel_xy".into(), json!([rx, ry]));
                }
            }
            flow_steps.push(Value::Object(click_step));
        }
    }

    if is_secret {
        let env_name = format!("CUA_SECRET_{}", secret_placeholders.len() + 1);
        secret_placeholders.push(env_name.clone());
        obj.insert("secret_env".into(), json!(env_name));
    } else {
        // Check explicit binding first, then auto-parameterize.
        let mut matched_explicit = false;
        let mut rendered = text.to_string();
        for (param, lit) in explicit_params {
            if !lit.is_empty() && rendered.contains(lit.as_str()) {
                rendered = rendered.replace(lit.as_str(), &format!("{{{{{param}}}}}"));
                matched_explicit = true;
            }
        }
        if !matched_explicit && auto_parameterize && !text.is_empty() {
            let param_name = slugify_param_name(target, *auto_idx, used_params);
            *auto_idx += 1;
            used_params.insert(param_name.clone());
            defaults.insert(param_name.clone(), text.to_string());
            rendered = format!("{{{{{param_name}}}}}");
        }
        obj.insert("text".into(), json!(rendered));
    }

    flow_steps.push(Value::Object(obj));
    if submit {
        flow_steps.push(json!({
            "op": "key",
            "combo": "Return",
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_automation_id_filters_dynamic_framework_ids_and_uuids() {
        assert!(is_stable_automation_id("SearchBox"));
        assert!(is_stable_automation_id("btn_save_report"));
        assert!(!is_stable_automation_id(""));
        assert!(!is_stable_automation_id("12345"));
        assert!(!is_stable_automation_id("radix-:r1a:"));
        assert!(!is_stable_automation_id("ember402"));
        assert!(!is_stable_automation_id(
            "550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(!is_stable_automation_id("abcdef0123456789abcdef"));
    }

    #[test]
    fn compiles_demo_session_into_semantic_parameterized_flow_skill_with_secret_guard() {
        let _env_guard = crate::skill_compiler::TEST_SKILL_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("cua_demo_rec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("CUA_HUB_SKILLS_DIR", &dir);

        let search_box = RecordedTargetHint {
            window_id: Some(10),
            app: "notepad".into(),
            window_title: "Untitled - Notepad".into(),
            window_rect: Some((100, 100, 800, 600)),
            control_type: "Edit".into(),
            name: "File name".into(),
            automation_id: "FileNameEdit".into(),
            container: Some("Save As".into()),
            current_value: None,
            is_password: false,
            is_forbidden: false,
        };
        let pw_box = RecordedTargetHint {
            window_id: Some(10),
            app: "notepad".into(),
            window_title: "Untitled - Notepad".into(),
            window_rect: Some((100, 100, 800, 600)),
            control_type: "Edit".into(),
            name: "Password".into(),
            automation_id: "radix-:r9:".into(), // unstable -> falls back to role+name
            container: Some("Save As".into()),
            current_value: None,
            is_password: true,
            is_forbidden: false,
        };
        let save_btn = RecordedTargetHint {
            window_id: Some(10),
            app: "notepad".into(),
            window_title: "Untitled - Notepad".into(),
            window_rect: Some((100, 100, 800, 600)),
            control_type: "Button".into(),
            name: "Save".into(),
            automation_id: String::new(),
            container: Some("Save As".into()),
            current_value: None,
            is_password: false,
            is_forbidden: false,
        };

        let session = RecordedSession {
            session_id: "demo-1".into(),
            name: Some("save_report".into()),
            started_at_ms: 1000,
            ended_at_ms: 2500,
            raw_events: 18,
            dropped_forbidden: 0,
            steps: vec![
                RecordedStep::Click {
                    x: 240,
                    y: 220,
                    button: MouseButton::Left,
                    double: false,
                    ts_ms: 1100,
                    target: Some(search_box.clone()),
                },
                RecordedStep::TypeText {
                    text: "Q4_Report.csv".into(),
                    is_secret: false,
                    submit: false,
                    ts_ms: 1300,
                    target: Some(search_box),
                },
                RecordedStep::TypeText {
                    text: String::new(),
                    is_secret: true,
                    submit: false,
                    ts_ms: 1600,
                    target: Some(pw_box),
                },
                RecordedStep::Click {
                    x: 520,
                    y: 480,
                    button: MouseButton::Left,
                    double: false,
                    ts_ms: 1900,
                    target: Some(save_btn),
                },
            ],
        };

        let report =
            compile_recorded_session(&session, Some("save_report"), "Save report demo", &[], true)
                .unwrap();

        assert!(report.saved_path.is_some());
        // Steps: focus(notepad) + set_value(file_name_edit) + set_value(secret_env) + click(Save)
        assert_eq!(report.steps.len(), 4, "steps: {:?}", report.steps);
        assert_eq!(report.steps[0]["op"], "focus");
        assert_eq!(report.steps[1]["op"], "set_value");
        assert_eq!(report.steps[1]["selector"], "role:Edit && id:FileNameEdit");
        assert_eq!(report.steps[1]["text"], "{{file_name_edit}}");
        assert_eq!(report.steps[1]["rel_xy"], json!([140, 120]));
        assert_eq!(
            report.defaults.get("file_name_edit").map(String::as_str),
            Some("Q4_Report.csv")
        );

        assert_eq!(report.steps[2]["secret_env"], "CUA_SECRET_1");
        assert!(report.steps[2].get("text").is_none());
        assert_eq!(
            report.steps[2]["selector"],
            "role:Edit && name:Password && container:Save As"
        );

        assert_eq!(report.steps[3]["op"], "click");
        assert_eq!(
            report.steps[3]["selector"],
            "role:Button && name:Save && container:Save As"
        );

        let loaded = skill_compiler::load_skill(&dir, "save_report").unwrap();
        // Default values allow running with empty vars OR custom override!
        let default_rendered =
            skill_compiler::render_skill_flow_steps(&loaded, &HashMap::new()).unwrap();
        assert_eq!(default_rendered[1]["text"], "Q4_Report.csv");

        let mut custom = HashMap::new();
        custom.insert("file_name_edit".into(), "Annual_2026.csv".into());
        let custom_rendered = skill_compiler::render_skill_flow_steps(&loaded, &custom).unwrap();
        assert_eq!(custom_rendered[1]["text"], "Annual_2026.csv");

        std::env::remove_var("CUA_HUB_SKILLS_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
