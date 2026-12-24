//! Declarative multi-step workflow engine (`run_flow`) with unified semantic selectors,
//! desktop + browser `fill_form`, conditional `wait_for`, assertions, `background_preferred`
//! execution, HITL pause/resume, and compact `RuntimeLedger` output.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use cua_engine_access::target::Target;
use serde_json::{json, Value};

use super::call_tool_single;
use super::protocol::{tool_err, tool_ok};
use super::tools_desktop::{resolve_window_arg, window_arg_id};

pub const MAX_FLOW_STEPS: usize = 30;
pub const DEFAULT_FLOW_SETTLE_MS: u64 = 60;
pub const MAX_FLOW_SETTLE_MS: u64 = 5_000;
pub const MAX_WAIT_MS: u64 = 60_000;
const SETTLE_PROBE_STEP_MS: u64 = 15;

/// Effective inter-step settle budget: pure value/text/key steps only need a
/// brief 5ms yield, while click/invoke/navigate steps poll every 15ms and exit
/// early as soon as the target window's structural hash stabilizes.
pub(crate) fn effective_settle_budget_ms(budget_ms: u64, prev_op: Option<&str>) -> u64 {
    if matches!(prev_op, Some("set_value" | "type" | "key" | "fill_form")) {
        budget_ms.min(5)
    } else {
        budget_ms
    }
}

async fn settle_until_ui_ready(window_arg: Option<&Value>, budget_ms: u64, prev_op: Option<&str>) {
    let budget = effective_settle_budget_ms(budget_ms, prev_op);
    if budget == 0 {
        return;
    }
    if budget <= SETTLE_PROBE_STEP_MS {
        tokio::time::sleep(std::time::Duration::from_millis(budget)).await;
        return;
    }

    let target_win_id = window_arg.and_then(window_arg_id);
    let probe_hash = |win_id: Option<u32>| -> Option<u64> {
        let wid = win_id?;
        let wins = cua_io::list_windows(None, false).ok()?;
        let win = wins.into_iter().find(|w| w.id == wid)?;
        Some(super::tools_desktop::window_structural_hash(&win))
    };

    let deadline = Instant::now() + std::time::Duration::from_millis(budget);
    let mut prev_hash = probe_hash(target_win_id);
    let mut stable_ticks = 0u8;

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let step = remaining.min(std::time::Duration::from_millis(SETTLE_PROBE_STEP_MS));
        if step.is_zero() {
            break;
        }
        tokio::time::sleep(step).await;
        let cur_hash = probe_hash(target_win_id);
        match (prev_hash, cur_hash) {
            (Some(a), Some(b)) if a == b => {
                stable_ticks += 1;
                if stable_ticks >= 1 {
                    break;
                }
            }
            (None, None) => {
                // No window handle to probe (e.g., browser-only or headless):
                // exit after one probe tick rather than sleeping the full budget.
                break;
            }
            _ => {
                prev_hash = cur_hash;
                stable_ticks = 0;
            }
        }
    }
}

static NEXT_FLOW_PAUSE_ID: AtomicU64 = AtomicU64::new(1);
static PAUSED_FLOWS: Mutex<Option<HashMap<String, PausedFlow>>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub struct PausedFlow {
    pub token: String,
    pub window: Option<Value>,
    pub session_id: Option<String>,
    pub background_preferred: bool,
    pub settle_ms: u64,
    pub auto_dialogs: Option<Value>,
    pub steps: Vec<Value>,
    pub next_index: usize,
    pub reason: String,
    pub extracted: HashMap<String, Value>,
}

/// Unified semantic selector accepted by `run_flow` across desktop UIA/AT-SPI and browser CDP.
#[derive(Debug, Clone, PartialEq)]
pub enum SemanticSelector {
    /// Browser CDP ref (`ref:f0-42` or bare `f0-42`).
    BrowserRef(String),
    /// Browser CSS selector (`css:#login button`).
    BrowserCss(String),
    /// Browser text selector (`text=Submit`).
    BrowserText(String),
    /// Indexed element from a prior `window_state` observation (`index:12`).
    ElementIndex(usize),
    /// Desktop semantic control selector (`role:Button && name:Save && container:Dialog && nth:0`,
    /// `id:SubmitBtn`, or plain name substring).
    DesktopTarget(Target),
}

/// Parse a compact semantic selector string into a [`SemanticSelector`].
///
/// Supported syntax:
/// - `ref:f0-42` -> Browser CDP ref
/// - `css:#submit` -> Browser CSS selector
/// - `text=Submit` -> Browser text selector
/// - `index:12` -> Desktop observation element index
/// - `id:SubmitBtn` -> Desktop AutomationId target
/// - `role:Button && name:Save && container:Toolbar && nth:0` -> Composite desktop Target
/// - Plain string -> Desktop name substring Target
pub fn parse_semantic_selector(raw: &str) -> Result<SemanticSelector, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("selector must not be empty".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let r = rest.trim();
        if r.is_empty() {
            return Err("`ref:` selector is empty".to_string());
        }
        return Ok(SemanticSelector::BrowserRef(r.to_string()));
    }
    if let Some(rest) = trimmed.strip_prefix("css:") {
        let s = rest.trim();
        if s.is_empty() {
            return Err("`css:` selector is empty".to_string());
        }
        return Ok(SemanticSelector::BrowserCss(s.to_string()));
    }
    if trimmed.starts_with("text=") {
        return Ok(SemanticSelector::BrowserText(trimmed.to_string()));
    }
    if let Some(rest) = trimmed.strip_prefix("index:") {
        let idx = rest
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid `index:` selector `{trimmed}`"))?;
        return Ok(SemanticSelector::ElementIndex(idx));
    }

    if trimmed.contains("&&")
        || trimmed.starts_with("role:")
        || trimmed.starts_with("name:")
        || trimmed.starts_with("container:")
        || trimmed.starts_with("nth:")
    {
        let mut name: Option<String> = None;
        let mut role: Option<String> = None;
        let mut container: Option<String> = None;
        let mut nth: Option<usize> = None;

        for part in trimmed.split("&&") {
            let clause = part.trim();
            if clause.is_empty() {
                continue;
            }
            if let Some(v) = clause.strip_prefix("role:") {
                let v = v.trim();
                if !v.is_empty() {
                    role = Some(v.to_string());
                }
            } else if let Some(v) = clause.strip_prefix("name:") {
                let v = v.trim();
                if !v.is_empty() {
                    name = Some(v.to_string());
                }
            } else if let Some(v) = clause.strip_prefix("id:") {
                let v = v.trim();
                if !v.is_empty() {
                    name = Some(format!("id:{v}"));
                }
            } else if let Some(v) = clause.strip_prefix("container:") {
                let v = v.trim();
                if !v.is_empty() {
                    container = Some(v.to_string());
                }
            } else if let Some(v) = clause.strip_prefix("nth:") {
                nth = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|_| format!("invalid `nth:` value in `{trimmed}`"))?,
                );
            } else if name.is_none() {
                name = Some(clause.to_string());
            } else {
                return Err(format!(
                    "unrecognized selector clause `{clause}` in `{trimmed}`"
                ));
            }
        }

        // Allow role-only selectors by matching any name (`""` substring matches all names).
        let final_name = name.unwrap_or_default();
        if final_name.is_empty() && role.is_none() {
            return Err(format!(
                "selector `{trimmed}` specifies neither name nor role"
            ));
        }
        return Ok(SemanticSelector::DesktopTarget(Target {
            name: final_name,
            role,
            nth,
            container,
        }));
    }

    Ok(SemanticSelector::DesktopTarget(Target::by_name(trimmed)))
}

pub(super) fn target_to_json(target: &Target) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("name".into(), json!(target.name));
    if let Some(ref r) = target.role {
        obj.insert("role".into(), json!(r));
    }
    if let Some(n) = target.nth {
        obj.insert("nth".into(), json!(n));
    }
    if let Some(ref c) = target.container {
        obj.insert("container".into(), json!(c));
    }
    Value::Object(obj)
}

fn resolve_step_secret_text(step: &Value) -> Result<(String, String), Value> {
    let secret_env = step["secret_env"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let plain = step["text"].as_str().or_else(|| step["value"].as_str());
    match (secret_env, plain) {
        (Some(_), Some(_)) => Err(tool_err(
            "pass either `text`/`value` or `secret_env`, not both",
        )),
        (Some(var), None) => {
            let val = std::env::var(var)
                .map_err(|_| tool_err(format!("secret_env `{var}` is not set")))?;
            if val.is_empty() {
                return Err(tool_err(format!("secret_env `{var}` is empty")));
            }
            Ok((val, format!("<secret:env:{var}>")))
        }
        (None, Some(t)) => Ok((t.to_string(), format!("{} chars", t.chars().count()))),
        (None, None) => Err(tool_err("step requires `text`/`value` or `secret_env`")),
    }
}

fn store_paused_flow(paused: PausedFlow) {
    if let Ok(mut g) = PAUSED_FLOWS.lock() {
        g.get_or_insert_with(Default::default)
            .insert(paused.token.clone(), paused);
    }
}

pub fn take_paused_flow(token: &str) -> Option<PausedFlow> {
    PAUSED_FLOWS
        .lock()
        .ok()
        .and_then(|mut g| g.as_mut()?.remove(token))
}

pub fn has_paused_flow(token: &str) -> bool {
    PAUSED_FLOWS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|m| m.contains_key(token)))
        .unwrap_or(false)
}

/// Resume a previously paused `run_flow` by its `resume_token` (`flow-pause-*`).
pub async fn resume_flow(args: &Value) -> Value {
    let Some(token) = args["resume_token"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return tool_err("missing string argument `resume_token`");
    };
    let Some(paused) = take_paused_flow(token) else {
        return tool_err(json!({
            "ok": false,
            "error": {
                "code": "invalid_resume_token",
                "message": format!("no paused flow found for `{token}`"),
                "retry": false
            }
        }));
    };
    let remaining: Vec<Value> = paused.steps.into_iter().skip(paused.next_index).collect();
    if remaining.is_empty() {
        return tool_ok(json!({
            "ok": true,
            "resumed": true,
            "previous_pause_reason": paused.reason,
            "ran": 0,
            "planned": 0,
            "note": "paused flow had no remaining steps"
        }));
    }
    let prev_reason = paused.reason;
    let mut resume_args = json!({
        "steps": remaining,
        "settle_ms": paused.settle_ms,
        "background_preferred": paused.background_preferred,
    });
    if let Some(w) = args.get("window").cloned().or(paused.window) {
        resume_args["window"] = w;
    }
    if let Some(sid) = args["session_id"]
        .as_str()
        .map(str::to_string)
        .or(paused.session_id)
    {
        resume_args["session_id"] = json!(sid);
    }
    if let Some(ad) = args.get("auto_dialogs").cloned().or(paused.auto_dialogs) {
        resume_args["auto_dialogs"] = ad;
    }
    let _ = prev_reason;
    run_flow_with_extracted(&resume_args, paused.extracted).await
}

fn lookup_extracted_path(extracted: &HashMap<String, Value>, path: &str) -> Option<String> {
    let mut parts = path.split('.').filter(|s| !s.is_empty());
    let root = parts.next()?;
    let mut cur = extracted.get(root)?;
    for seg in parts {
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    match cur {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn resolve_extracted_templates(
    input: &str,
    extracted: &HashMap<String, Value>,
) -> std::result::Result<String, String> {
    const PREFIX: &str = "{{extracted.";
    if !input.contains(PREFIX) {
        return Ok(input.to_string());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(PREFIX) {
        out.push_str(&rest[..start]);
        let after_prefix = &rest[start + PREFIX.len()..];
        let Some(end) = after_prefix.find("}}") else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let path = after_prefix[..end].trim();
        let resolved = lookup_extracted_path(extracted, path).ok_or_else(|| {
            format!("unresolved template `{{{{extracted.{path}}}}}` in flow step")
        })?;
        out.push_str(&resolved);
        rest = &after_prefix[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Interpolate `{{extracted.<path>}}` strictly into safe data fields (`text`, `value`,
/// `text_contains`, `url_contains`, and `fields[*].{text,value}` when no `secret_env` is set).
/// Control-flow and privilege fields (`op`, `selector`, `combo`, `url`, `secret_env`,
/// `window`, `session_id`, `allow_unsafe_schemes`) are never interpolated so untrusted
/// page/control text cannot redirect actions or widen permissions.
fn interpolate_extracted_step(
    step: &Value,
    extracted: &HashMap<String, Value>,
) -> std::result::Result<Value, String> {
    let Some(obj) = step.as_object() else {
        return Ok(step.clone());
    };
    let has_secret_env = obj
        .get("secret_env")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let mut cloned: Option<serde_json::Map<String, Value>> = None;

    for key in ["text", "value", "text_contains", "url_contains"] {
        if has_secret_env && matches!(key, "text" | "value") {
            continue;
        }
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            if raw.contains("{{extracted.") {
                let resolved = resolve_extracted_templates(raw, extracted)?;
                cloned
                    .get_or_insert_with(|| obj.clone())
                    .insert(key.to_string(), json!(resolved));
            }
        }
    }

    if let Some(fields) = obj.get("fields").and_then(Value::as_array) {
        let mut new_fields: Option<Vec<Value>> = None;
        for (i, field) in fields.iter().enumerate() {
            let Some(fobj) = field.as_object() else {
                continue;
            };
            let field_secret = fobj
                .get("secret_env")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if field_secret {
                continue;
            }
            for key in ["text", "value"] {
                if let Some(raw) = fobj.get(key).and_then(Value::as_str) {
                    if raw.contains("{{extracted.") {
                        let resolved = resolve_extracted_templates(raw, extracted)?;
                        let arr = new_fields.get_or_insert_with(|| fields.clone());
                        if let Some(m) = arr[i].as_object_mut() {
                            m.insert(key.to_string(), json!(resolved));
                        }
                    }
                }
            }
        }
        if let Some(arr) = new_fields {
            cloned
                .get_or_insert_with(|| obj.clone())
                .insert("fields".to_string(), Value::Array(arr));
        }
    }

    Ok(match cloned {
        Some(map) => Value::Object(map),
        None => step.clone(),
    })
}

fn compact_step_timings(t: &cua_core::state::StepTimings) -> Option<Value> {
    let mut map = serde_json::Map::new();
    if t.capture_ms > 0 {
        map.insert("capture_ms".into(), json!(t.capture_ms));
    }
    if t.resolve_ms > 0 {
        map.insert("resolve_ms".into(), json!(t.resolve_ms));
    }
    if t.inject_ms > 0 {
        map.insert("inject_ms".into(), json!(t.inject_ms));
    }
    if t.settle_ms > 0 {
        map.insert("settle_ms".into(), json!(t.settle_ms));
    }
    if t.verify_ms > 0 {
        map.insert("verify_ms".into(), json!(t.verify_ms));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

fn result_text(res: &Value) -> String {
    res["content"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn is_err(res: &Value) -> bool {
    res["isError"].as_bool().unwrap_or(false)
}

/// Execute a declarative multi-step workflow (`run_flow`).
pub async fn run_flow(args: &Value) -> Value {
    run_flow_with_extracted(args, HashMap::new()).await
}

async fn run_flow_with_extracted(args: &Value, initial_extracted: HashMap<String, Value>) -> Value {
    super::dialog_guard::scope_flow_exec(run_flow_with_extracted_inner(args, initial_extracted))
        .await
}

async fn run_flow_with_extracted_inner(
    args: &Value,
    initial_extracted: HashMap<String, Value>,
) -> Value {
    let Some(steps_arr) = args["steps"].as_array() else {
        return tool_err("`run_flow` requires a non-empty `steps` array");
    };
    if steps_arr.is_empty() {
        return tool_err("`run_flow` `steps` array must not be empty");
    }
    if steps_arr.len() > MAX_FLOW_STEPS {
        return tool_err(format!(
            "`run_flow` supports at most {MAX_FLOW_STEPS} steps per call, got {}",
            steps_arr.len()
        ));
    }

    let default_window = args.get("window").filter(|v| !v.is_null()).cloned();
    let default_session_id = args["session_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let default_obs_id = args["observation_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let background_preferred = args["background_preferred"].as_bool().unwrap_or(true);
    let self_heal = args["self_heal"].as_bool().unwrap_or(true);
    let settle_ms = args["settle_ms"]
        .as_u64()
        .unwrap_or(DEFAULT_FLOW_SETTLE_MS)
        .min(MAX_FLOW_SETTLE_MS);
    let observe_after = args["observe_after"].as_bool().unwrap_or(false);
    let raw_auto_dialogs = args.get("auto_dialogs").cloned();
    let (use_dialog_store, inline_dialog_rules) = match parse_auto_dialogs_config(args) {
        Ok(cfg) => cfg,
        Err(e) => return tool_err(e),
    };

    // Pre-validate every step's `op` / `do` so a typo in step 10 never executes steps 0..9.
    for (i, step) in steps_arr.iter().enumerate() {
        let Some(op) = step_op(step) else {
            return tool_err(format!("step {i} must specify a string `op` (or `do`)"));
        };
        if !is_supported_op(&op) {
            return tool_err(format!(
                "step {i} has unsupported op `{op}`; supported: focus, click, invoke, type, set_value, fill_form, key, if_dialog, scroll, secondary, navigate, wait_for, assert, extract, clipboard_set, clipboard_get, sub_goal, pause_for_human"
            ));
        }
        if let Some(sel) = step["selector"].as_str() {
            if let Err(e) = parse_semantic_selector(sel) {
                return tool_err(format!("step {i} invalid selector: {e}"));
            }
        }
    }

    struct AgentBusyGuard;
    impl Drop for AgentBusyGuard {
        fn drop(&mut self) {
            cua_io::supervise::global_state().set_agent_busy(false);
        }
    }
    let global_takeover = cua_io::supervise::global_state();
    let epoch0 = global_takeover.abort_epoch();
    global_takeover.set_agent_busy(true);
    let _busy_guard = AgentBusyGuard;

    let started = Instant::now();
    let mut ledger_steps: Vec<Value> = Vec::with_capacity(steps_arr.len());
    let mut extracted: HashMap<String, Value> = initial_extracted;
    let mut verified_effects: usize = 0;
    let mut healed_steps: usize = 0;
    let mut failed: Option<(usize, String)> = None;
    let mut active_window = default_window.clone();
    let mut active_session = default_session_id.clone();

    for (idx, step) in steps_arr.iter().enumerate() {
        // Respect human control ownership and abort_epoch immediately before every step.
        let epoch_preempted = global_takeover.abort_epoch() != epoch0;
        if epoch_preempted || cua_io::supervise::is_manual_hold() {
            let reason = if epoch_preempted {
                "abort_epoch_preempted"
            } else {
                "control_held_by_human"
            };
            let token = format!(
                "flow-pause-{}",
                NEXT_FLOW_PAUSE_ID.fetch_add(1, Ordering::Relaxed)
            );
            store_paused_flow(PausedFlow {
                token: token.clone(),
                window: active_window.clone(),
                session_id: active_session.clone(),
                background_preferred,
                settle_ms,
                auto_dialogs: raw_auto_dialogs.clone(),
                steps: steps_arr.clone(),
                next_index: idx,
                reason: reason.to_string(),
                extracted: extracted.clone(),
            });
            return tool_err(json!({
                "ok": false,
                "paused": true,
                "pause_reason": reason,
                "stopped_at": idx,
                "ran": ledger_steps.len(),
                "planned": steps_arr.len(),
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "verified_effects": verified_effects,
                "resume_token": token,
                "steps": ledger_steps,
                "extracted": extracted,
                "next": "Human preempted or holds control (Ctrl+Alt+M to switch back); call human(action=\"resume_chain\", resume_token=...) to continue."
            }));
        }

        let mut step_timings = cua_core::state::StepTimings::default();
        if idx > 0 && settle_ms > 0 {
            let settle_start = Instant::now();
            let prev_op = steps_arr.get(idx - 1).and_then(step_op);
            settle_until_ui_ready(active_window.as_ref(), settle_ms, prev_op.as_deref()).await;
            step_timings.settle_ms = settle_start.elapsed().as_millis() as u64;
        }

        let op = step_op(step).unwrap_or_default();
        let step_win = step
            .get("window")
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| active_window.clone());
        let step_sid = step["session_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| active_session.clone());
        let step_obs = step["observation_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| default_obs_id.clone());
        let step_bg = step["background_preferred"]
            .as_bool()
            .unwrap_or(background_preferred);
        let step_heal = step["self_heal"].as_bool().unwrap_or(self_heal);

        if op == "pause_for_human" {
            let reason = step["reason"]
                .as_str()
                .unwrap_or("Human assistance requested (CAPTCHA / login / confirmation)")
                .to_string();
            cua_io::supervise::notify_waiting_human("等待人工处理");
            let token = format!(
                "flow-pause-{}",
                NEXT_FLOW_PAUSE_ID.fetch_add(1, Ordering::Relaxed)
            );
            store_paused_flow(PausedFlow {
                token: token.clone(),
                window: step_win.clone(),
                session_id: step_sid.clone(),
                background_preferred,
                settle_ms,
                auto_dialogs: raw_auto_dialogs.clone(),
                steps: steps_arr.clone(),
                next_index: idx + 1,
                reason: reason.clone(),
                extracted: extracted.clone(),
            });
            ledger_steps.push(json!({
                "step": idx,
                "op": "pause_for_human",
                "ok": true,
                "detail": reason,
            }));
            return tool_ok(json!({
                "ok": true,
                "paused": true,
                "pause_reason": "pause_for_human",
                "reason": reason,
                "stopped_at": idx,
                "ran": ledger_steps.len(),
                "planned": steps_arr.len(),
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "verified_effects": verified_effects,
                "resume_token": token,
                "steps": ledger_steps,
                "extracted": extracted,
            }));
        }

        super::tools_desktop::reset_step_resolve_ms();
        let is_desktop_mutating = step_sid.is_none()
            && matches!(
                op.as_str(),
                "click"
                    | "invoke"
                    | "type"
                    | "set_value"
                    | "fill_form"
                    | "key"
                    | "secondary"
                    | "if_dialog"
                    | "confirm_dialog"
            );
        let allow_session_dialogs = use_dialog_store;
        let mut drained_for_step: Vec<Value> = Vec::new();
        if is_desktop_mutating && !matches!(op.as_str(), "if_dialog" | "confirm_dialog") {
            let pre_drained = super::dialog_guard::drain_matching_dialogs(
                step_win.as_ref(),
                &inline_dialog_rules,
                use_dialog_store,
                allow_session_dialogs,
                step_bg,
                0,
                super::dialog_guard::MAX_CONSECUTIVE_AUTO_DIALOGS,
            )
            .await;
            drained_for_step.extend(pre_drained);
        }

        let resolved_step_res = interpolate_extracted_step(step, &extracted);
        let pre_dialog = if is_desktop_mutating {
            if let Ok(ref resolved_step) = resolved_step_res {
                let resolved_win = step_win.as_ref().and_then(|w| resolve_window_arg(w).ok());
                let mapped_tool = match op.as_str() {
                    "invoke" => "invoke_control",
                    other => other,
                };
                super::dialog_guard::capture_pre_action_dialog(
                    mapped_tool,
                    resolved_step,
                    resolved_win.as_ref(),
                )
            } else {
                None
            }
        } else {
            None
        };

        let exec_start = Instant::now();
        let mut res = match &resolved_step_res {
            Ok(resolved_step) => {
                execute_flow_step(
                    &op,
                    resolved_step,
                    step_win.as_ref(),
                    step_sid.as_deref(),
                    step_obs.as_deref(),
                    step_bg,
                    step_heal,
                    &mut extracted,
                    &mut active_window,
                    &mut active_session,
                )
                .await
            }
            Err(msg) => tool_err(msg),
        };

        // On failure, check whether a known/learned modal popup blocked the step;
        // if we clear >=1 blocking dialog, automatically retry the step once.
        let mut recovered_via_dialog = false;
        if is_err(&res) && is_desktop_mutating {
            if let Ok(ref resolved_step) = resolved_step_res {
                let err_drained = super::dialog_guard::drain_matching_dialogs(
                    step_win.as_ref(),
                    &inline_dialog_rules,
                    use_dialog_store,
                    allow_session_dialogs,
                    step_bg,
                    60,
                    super::dialog_guard::MAX_CONSECUTIVE_AUTO_DIALOGS,
                )
                .await;
                let cleared_any = err_drained
                    .iter()
                    .any(|d| d["handled"].as_bool() == Some(true));
                drained_for_step.extend(err_drained);
                if cleared_any {
                    recovered_via_dialog = true;
                    res = execute_flow_step(
                        &op,
                        resolved_step,
                        step_win.as_ref(),
                        step_sid.as_deref(),
                        step_obs.as_deref(),
                        step_bg,
                        step_heal,
                        &mut extracted,
                        &mut active_window,
                        &mut active_session,
                    )
                    .await;
                }
            }
        }

        let exec_ms = exec_start.elapsed().as_millis() as u64;
        let resolve_ms = super::tools_desktop::take_step_resolve_ms().min(exec_ms);
        step_timings.resolve_ms = resolve_ms;
        let active_ms = exec_ms.saturating_sub(resolve_ms);
        match op.as_str() {
            "extract" | "sense" => step_timings.capture_ms = active_ms,
            "assert" | "wait_for" | "if_dialog" | "confirm_dialog" => {
                step_timings.verify_ms = active_ms;
            }
            _ => step_timings.inject_ms = active_ms,
        }

        let ok = !is_err(&res);
        let detail = result_text(&res);
        let healed = ok && (detail.contains("[healed_via=") || recovered_via_dialog);
        if healed {
            healed_steps += 1;
        }
        if ok && (detail.contains("effect=changed") || detail.contains("\"ok\":true")) {
            verified_effects += 1;
        }
        let compact_detail: String = detail.chars().take(280).collect();
        let mut step_entry = json!({
            "step": idx,
            "op": op,
            "ok": ok,
            "detail": compact_detail,
        });
        if let Some(timings_obj) = compact_step_timings(&step_timings) {
            step_entry["timings"] = timings_obj;
        }
        if healed {
            step_entry["healed"] = json!(true);
        }
        if ok && is_desktop_mutating {
            let resolved_win = step_win.as_ref().and_then(|w| resolve_window_arg(w).ok());
            let learned = if let Some((ref summary, ref action)) = pre_dialog {
                super::dialog_guard::learn_if_dialog_dismissed(
                    summary,
                    action.clone(),
                    resolved_win.as_ref(),
                )
                .await
            } else {
                false
            };
            if learned {
                step_entry["dialog_learned"] = json!(true);
            }
            let wait_ms = if learned { 90 } else { 80 };
            let post_drained = super::dialog_guard::drain_matching_dialogs(
                step_win.as_ref(),
                &inline_dialog_rules,
                use_dialog_store,
                allow_session_dialogs,
                step_bg,
                wait_ms,
                super::dialog_guard::MAX_CONSECUTIVE_AUTO_DIALOGS,
            )
            .await;
            drained_for_step.extend(post_drained);
        }
        if !drained_for_step.is_empty() {
            if drained_for_step.len() == 1 {
                step_entry["auto_dialog"] = drained_for_step[0].clone();
            }
            step_entry["auto_dialogs"] = json!(drained_for_step);
        }
        ledger_steps.push(step_entry);

        if !ok {
            let optional = step["optional"].as_bool().unwrap_or(false);
            if !optional {
                failed = Some((idx, detail));
                break;
            }
        }
    }

    let mut ledger = json!({
        "ok": failed.is_none(),
        "ran": ledger_steps.len(),
        "planned": steps_arr.len(),
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "verified_effects": verified_effects,
        "healed_steps": healed_steps,
        "background_preferred": background_preferred,
        "steps": ledger_steps,
    });
    if !extracted.is_empty() {
        ledger["extracted"] = json!(extracted);
    }
    if let Some((at, ref err_msg)) = failed {
        ledger["stopped_at"] = json!(at);
        ledger["error"] = json!(err_msg);
    }

    let mut content = vec![json!({ "type": "text", "text": ledger.to_string() })];

    if observe_after || failed.is_some() {
        if let Some(ref sid) = active_session {
            let obs = call_tool_single(
                "browser_state",
                &json!({ "session_id": sid, "include_screenshot": false, "max_ax": 60 }),
            )
            .await;
            if let Some(parts) = obs["content"].as_array() {
                content.extend(parts.iter().cloned());
            }
        } else if let Some(ref win) = active_window {
            let obs = call_tool_single(
                "window_state",
                &json!({
                    "window": win,
                    "include_screenshot": false,
                    "include_text": true,
                    "include_related": true,
                    "interactive_only": true,
                    "max_nodes": 120
                }),
            )
            .await;
            if let Some(parts) = obs["content"].as_array() {
                content.extend(parts.iter().cloned());
            }
        }
    }

    json!({
        "content": content,
        "isError": failed.is_some(),
    })
}

fn step_op(step: &Value) -> Option<String> {
    step["op"]
        .as_str()
        .or_else(|| step["do"].as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn is_supported_op(op: &str) -> bool {
    matches!(
        op,
        "focus"
            | "click"
            | "invoke"
            | "type"
            | "set_value"
            | "fill_form"
            | "key"
            | "if_dialog"
            | "confirm_dialog"
            | "scroll"
            | "secondary"
            | "navigate"
            | "wait_for"
            | "assert"
            | "extract"
            | "clipboard_set"
            | "clipboard_get"
            | "pause_for_human"
            | "sub_goal"
            | "annotate"
    )
}

const DESTRUCTIVE_KEYWORDS: &[&str] = &[
    "delete",
    "remove",
    "uninstall",
    "format",
    "erase",
    "wipe",
    "drop",
    "destroy",
    "purge",
    "删除",
    "彻底删除",
    "卸载",
    "格式化",
    "清空",
    "销毁",
];

/// Returns `true` when `label` contains a destructive action keyword.
pub fn is_destructive_label(label: &str) -> bool {
    let lower = label.to_lowercase();
    DESTRUCTIVE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Pure, zero-LLM local self-healing scorer over a live desktop accessibility snapshot.
///
/// Safety invariants:
/// - Never fuzzy-matches onto a destructive control (`Delete`, `格式化`, etc.) unless the
///   original selector/anchor explicitly requested that destructive keyword.
/// - Requires a strong score (`>= 75`) AND an unambiguous margin (`>= 15`) over any runner-up.
pub fn rank_desktop_heal_candidate(
    target: &Target,
    anchor: Option<&Value>,
    nodes: &[cua_engine_access::UiNode],
) -> Option<(cua_engine_access::UiNode, Target)> {
    let raw_id_from_target = target.name.strip_prefix("id:").map(str::trim);
    let anchor_id = anchor
        .and_then(|a| a["automation_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desired_id = raw_id_from_target.or(anchor_id);

    let desired_name = if raw_id_from_target.is_some() {
        anchor
            .and_then(|a| a["name"].as_str())
            .map(str::trim)
            .unwrap_or("")
    } else {
        target.name.trim()
    };
    let desired_role = target
        .role
        .as_deref()
        .or_else(|| anchor.and_then(|a| a["role"].as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let allow_destructive =
        is_destructive_label(desired_name) || desired_id.is_some_and(is_destructive_label);

    let norm_desired = desired_name.to_lowercase();
    let mut scored: Vec<(i32, usize)> = Vec::new();

    for (idx, node) in nodes.iter().enumerate() {
        let (_, _, nw, nh) = node.rect;
        if nw <= 0 && nh <= 0 && node.automation_id.is_empty() && node.name.is_empty() {
            continue;
        }
        if !allow_destructive
            && (is_destructive_label(&node.name) || is_destructive_label(&node.automation_id))
        {
            continue;
        }

        let mut score: i32 = 0;
        if let Some(did) = desired_id.filter(|s| !s.is_empty()) {
            if node.automation_id.eq_ignore_ascii_case(did) {
                score += 100;
            }
        }
        if !norm_desired.is_empty() && !node.name.trim().is_empty() {
            let norm_node = node.name.trim().to_lowercase();
            if norm_node == norm_desired {
                score += 85;
            } else if norm_node.starts_with(&norm_desired) || norm_desired.starts_with(&norm_node) {
                score += 60;
            } else if norm_node.contains(&norm_desired) {
                score += 48;
            }
        }
        if score == 0 {
            continue;
        }
        if let Some(drole) = desired_role {
            if node.control_type.eq_ignore_ascii_case(drole) {
                score += 30;
            } else if matches!(node.control_type.as_str(), "Window" | "Pane" | "Group") {
                score -= 35;
            } else {
                score -= 20;
            }
        }
        if score >= 75 {
            scored.push((score, idx));
        }
    }

    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    let &(best_score, best_idx) = scored.first()?;
    if let Some(&(second_score, _)) = scored.get(1) {
        if best_score - second_score < 15 {
            return None;
        }
    }

    let winner = nodes[best_idx].clone();
    let healed_name = if !winner.automation_id.trim().is_empty() {
        format!("id:{}", winner.automation_id.trim())
    } else {
        winner.name.trim().to_string()
    };
    if healed_name.is_empty() {
        return None;
    }
    let healed_target = Target {
        name: healed_name,
        role: if winner.control_type.is_empty() || winner.control_type == "Unknown" {
            None
        } else {
            Some(winner.control_type.clone())
        },
        nth: None,
        container: None,
    };
    Some((winner, healed_target))
}

/// Resolve window-relative `rel_xy` or absolute `fallback_xy` inside window bounds.
pub fn resolve_healed_xy(
    step: &Value,
    win_info: Option<&cua_io::WindowInfo>,
) -> Option<((i32, i32), &'static str)> {
    if let (Some(win), Some(rel)) = (win_info, step["rel_xy"].as_array()) {
        if rel.len() == 2 {
            if let (Some(rx), Some(ry)) = (rel[0].as_i64(), rel[1].as_i64()) {
                if rx >= 0 && ry >= 0 && rx < win.width as i64 && ry < win.height as i64 {
                    let ax = (win.x as i64).saturating_add(rx);
                    let ay = (win.y as i64).saturating_add(ry);
                    if let (Ok(x), Ok(y)) = (i32::try_from(ax), i32::try_from(ay)) {
                        return Some(((x, y), "window_rel_xy"));
                    }
                }
            }
        }
    }
    if let Some(fb) = step["fallback_xy"].as_array() {
        if fb.len() == 2 {
            if let (Some(fx), Some(fy)) = (fb[0].as_i64(), fb[1].as_i64()) {
                if let (Ok(x), Ok(y)) = (i32::try_from(fx), i32::try_from(fy)) {
                    if let Some(win) = win_info {
                        let right = win.x.saturating_add(win.width as i32);
                        let bottom = win.y.saturating_add(win.height as i32);
                        if x < win.x || x >= right || y < win.y || y >= bottom {
                            return None;
                        }
                    }
                    return Some(((x, y), "fallback_xy"));
                }
            }
        }
    }
    None
}

/// Pure zero-LLM Browser AX candidate self-healing matcher (`ref_id` recovery on DOM re-render).
pub fn rank_browser_heal_candidate(
    raw_selector: Option<&str>,
    anchor: Option<&Value>,
    candidates: &[Value],
) -> Option<String> {
    let sel_hint = raw_selector
        .and_then(|s| s.strip_prefix("text="))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desired_name = anchor
        .and_then(|a| a["name"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(sel_hint)?;
    let desired_role = anchor
        .and_then(|a| a["role"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let allow_destructive = is_destructive_label(desired_name);
    let norm_desired = desired_name.to_lowercase();

    let mut scored: Vec<(i32, String)> = Vec::new();
    for cand in candidates {
        let Some(ref_id) = cand["ref_id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let cname = cand["name"].as_str().unwrap_or("").trim();
        let crole = cand["role"].as_str().unwrap_or("").trim();
        if cname.is_empty() || (!allow_destructive && is_destructive_label(cname)) {
            continue;
        }
        let norm_c = cname.to_lowercase();
        let mut score = if norm_c == norm_desired {
            90
        } else if norm_c.starts_with(&norm_desired) || norm_desired.starts_with(&norm_c) {
            65
        } else if norm_c.contains(&norm_desired) {
            50
        } else {
            0
        };
        if score == 0 {
            continue;
        }
        if let Some(drole) = desired_role {
            if crole.eq_ignore_ascii_case(drole) {
                score += 25;
            }
        }
        if score >= 75 {
            scored.push((score, ref_id.to_string()));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    let (best_score, ref best_ref) = *scored.first()?;
    if let Some((second_score, _)) = scored.get(1) {
        if best_score - *second_score < 15 {
            return None;
        }
    }
    Some(best_ref.clone())
}

async fn try_heal_browser_ref(
    sid: &str,
    raw_selector: Option<&str>,
    step: &Value,
) -> Option<String> {
    let st = call_tool_single(
        "browser_state",
        &json!({
            "session_id": sid,
            "include_screenshot": false,
            "include_candidates": true,
            "max_ax": 80
        }),
    )
    .await;
    if is_err(&st) {
        return None;
    }
    let parsed: Value = serde_json::from_str(&result_text(&st)).ok()?;
    let cands = parsed["candidates"].as_array()?;
    rank_browser_heal_candidate(raw_selector, step.get("anchor"), cands)
}

fn tag_healed_result(mut res: Value, via: &str) -> Value {
    if !is_err(&res) {
        if let Some(arr) = res["content"].as_array_mut() {
            if let Some(first) = arr.first_mut() {
                if let Some(txt) = first["text"].as_str() {
                    first["text"] = json!(format!("{txt} [healed_via={via}]"));
                }
            }
        }
    }
    res
}

fn flow_cache_scope(win_info: Option<&cua_io::WindowInfo>) -> String {
    match win_info {
        Some(w) if !w.app.is_empty() => format!("flow:desktop:{}", w.app.to_ascii_lowercase()),
        Some(w) => format!("flow:desktop:win={}", w.id),
        None => "flow:desktop:global".to_string(),
    }
}

async fn try_heal_desktop_click(
    orig_sel: &str,
    target: &Target,
    step: &Value,
    window: Option<&Value>,
    background_preferred: bool,
) -> Option<Value> {
    let win_info = window.and_then(|w| resolve_window_arg(w).ok());
    let scope = flow_cache_scope(win_info.as_ref());

    // Stage 1: StateDb::element_cache lookup
    if let Some(db) = cua_core::state::global_db() {
        if let Ok(Some(cached_json)) = db.element_cache_get(&scope, orig_sel) {
            if let Ok(cached_target) = serde_json::from_str::<Target>(&cached_json) {
                let mut a = json!({
                    "target": target_to_json(&cached_target),
                    "background_preferred": background_preferred,
                });
                if let Some(w) = window {
                    a["window"] = w.clone();
                }
                let r = call_tool_single("invoke_control", &a).await;
                if !is_err(&r) {
                    return Some(tag_healed_result(r, "element_cache"));
                }
            }
        }
    }

    // Stage 2: Live Accessibility Tree local fuzzy anchor matching (0 LLM tokens)
    let snap = match win_info.as_ref() {
        Some(w) => cua_engine_access::snapshot_window(w.id, &w.app, &w.title, w.pid, 500, 12).ok(),
        None => cua_engine_access::snapshot(500, 10).ok(),
    };
    if let Some(snapshot) = snap {
        if let Some((_, healed_target)) =
            rank_desktop_heal_candidate(target, step.get("anchor"), &snapshot.nodes)
        {
            let mut a = json!({
                "target": target_to_json(&healed_target),
                "background_preferred": background_preferred,
            });
            if let Some(w) = window {
                a["window"] = w.clone();
            }
            let r = call_tool_single("invoke_control", &a).await;
            if !is_err(&r) {
                if let Some(db) = cua_core::state::global_db() {
                    let ser = target_to_json(&healed_target).to_string();
                    let _ = db.element_cache_upsert(&scope, orig_sel, &ser);
                }
                return Some(tag_healed_result(r, "ax_fuzzy"));
            }
        }
    }

    // Stage 3: Window-relative / fallback_xy coordinate recovery (0 LLM tokens)
    if let Some(((x, y), via)) = resolve_healed_xy(step, win_info.as_ref()) {
        if let Some(ref w) = win_info {
            let _ = cua_engine_access::focus_window(w.id);
        }
        let r = call_tool_single(
            "click",
            &json!({
                "x": x,
                "y": y,
                "right": step["right"].as_bool().unwrap_or(false),
                "double": step["double"].as_bool().unwrap_or(false),
            }),
        )
        .await;
        if !is_err(&r) {
            return Some(tag_healed_result(r, via));
        }
    }
    None
}

async fn try_heal_desktop_type(
    orig_sel: &str,
    target: &Target,
    payload: &str,
    step: &Value,
    window: Option<&Value>,
) -> Option<Value> {
    let win_info = window.and_then(|w| resolve_window_arg(w).ok());
    let scope = flow_cache_scope(win_info.as_ref());

    // Stage 1: StateDb::element_cache lookup
    if let Some(db) = cua_core::state::global_db() {
        if let Ok(Some(cached_json)) = db.element_cache_get(&scope, orig_sel) {
            if let Ok(cached_target) = serde_json::from_str::<Target>(&cached_json) {
                let mut a = json!({
                    "target": target_to_json(&cached_target),
                    "text": payload,
                });
                if let Some(w) = window {
                    a["window"] = w.clone();
                }
                let r = call_tool_single("set_control_text", &a).await;
                if !is_err(&r) {
                    return Some(tag_healed_result(r, "element_cache"));
                }
            }
        }
    }

    // Stage 2: Live Accessibility Tree local fuzzy anchor matching
    let snap = match win_info.as_ref() {
        Some(w) => cua_engine_access::snapshot_window(w.id, &w.app, &w.title, w.pid, 500, 12).ok(),
        None => cua_engine_access::snapshot(500, 10).ok(),
    };
    if let Some(snapshot) = snap {
        if let Some((_, healed_target)) =
            rank_desktop_heal_candidate(target, step.get("anchor"), &snapshot.nodes)
        {
            let mut a = json!({
                "target": target_to_json(&healed_target),
                "text": payload,
            });
            if let Some(w) = window {
                a["window"] = w.clone();
            }
            let r = call_tool_single("set_control_text", &a).await;
            if !is_err(&r) {
                if let Some(db) = cua_core::state::global_db() {
                    let ser = target_to_json(&healed_target).to_string();
                    let _ = db.element_cache_upsert(&scope, orig_sel, &ser);
                }
                return Some(tag_healed_result(r, "ax_fuzzy"));
            }
        }
    }

    // Stage 3: Window-relative coordinate click + type_text recovery
    if let Some(((x, y), via)) = resolve_healed_xy(step, win_info.as_ref()) {
        if let Some(ref w) = win_info {
            let _ = cua_engine_access::focus_window(w.id);
        }
        let click_r = call_tool_single("click", &json!({ "x": x, "y": y })).await;
        if !is_err(&click_r) {
            let type_r = call_tool_single("type_text", &json!({ "text": payload })).await;
            if !is_err(&type_r) {
                return Some(tag_healed_result(type_r, via));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn execute_flow_step(
    op: &str,
    step: &Value,
    window: Option<&Value>,
    session_id: Option<&str>,
    obs_id: Option<&str>,
    background_preferred: bool,
    self_heal: bool,
    extracted: &mut HashMap<String, Value>,
    active_window: &mut Option<Value>,
    active_session: &mut Option<String>,
) -> Value {
    match op {
        "focus" => {
            let Some(win) = window else {
                return tool_err("`focus` step requires `window`");
            };
            *active_window = Some(win.clone());
            call_tool_single("focus_window", &json!({ "window": win })).await
        }
        "navigate" => {
            let Some(url) = step["url"].as_str() else {
                return tool_err("`navigate` step requires `url`");
            };
            let sid = session_id.unwrap_or("default");
            *active_session = Some(sid.to_string());
            call_tool_single(
                "browser_navigate",
                &json!({
                    "session_id": sid,
                    "url": url,
                    "allow_unsafe_schemes": step["allow_unsafe_schemes"].as_bool().unwrap_or(false)
                }),
            )
            .await
        }
        "click" | "invoke" => {
            if let Some(ref_id) = step["ref_id"].as_str() {
                let sid = session_id.unwrap_or("default");
                let res = call_tool_single(
                    "browser_click",
                    &json!({ "session_id": sid, "ref_id": ref_id }),
                )
                .await;
                if is_err(&res) && self_heal {
                    if let Some(new_ref) = try_heal_browser_ref(sid, None, step).await {
                        let r2 = call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "ref_id": new_ref }),
                        )
                        .await;
                        if !is_err(&r2) {
                            return tag_healed_result(r2, "browser_ax");
                        }
                    }
                }
                return res;
            }
            if let Some(sel_str) = step["selector"].as_str() {
                match parse_semantic_selector(sel_str) {
                    Ok(SemanticSelector::BrowserRef(r)) => {
                        let sid = session_id.unwrap_or("default");
                        let res = call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "ref_id": r }),
                        )
                        .await;
                        if is_err(&res) && self_heal {
                            if let Some(new_ref) =
                                try_heal_browser_ref(sid, Some(sel_str), step).await
                            {
                                let r2 = call_tool_single(
                                    "browser_click",
                                    &json!({ "session_id": sid, "ref_id": new_ref }),
                                )
                                .await;
                                if !is_err(&r2) {
                                    return tag_healed_result(r2, "browser_ax");
                                }
                            }
                        }
                        return res;
                    }
                    Ok(SemanticSelector::BrowserCss(css)) => {
                        let sid = session_id.unwrap_or("default");
                        let res = call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "selector": css }),
                        )
                        .await;
                        if is_err(&res) && self_heal {
                            if let Some(new_ref) =
                                try_heal_browser_ref(sid, Some(sel_str), step).await
                            {
                                let r2 = call_tool_single(
                                    "browser_click",
                                    &json!({ "session_id": sid, "ref_id": new_ref }),
                                )
                                .await;
                                if !is_err(&r2) {
                                    return tag_healed_result(r2, "browser_ax");
                                }
                            }
                        }
                        return res;
                    }
                    Ok(SemanticSelector::BrowserText(txt)) => {
                        let sid = session_id.unwrap_or("default");
                        let res = call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "selector": txt }),
                        )
                        .await;
                        if is_err(&res) && self_heal {
                            if let Some(new_ref) =
                                try_heal_browser_ref(sid, Some(sel_str), step).await
                            {
                                let r2 = call_tool_single(
                                    "browser_click",
                                    &json!({ "session_id": sid, "ref_id": new_ref }),
                                )
                                .await;
                                if !is_err(&r2) {
                                    return tag_healed_result(r2, "browser_ax");
                                }
                            }
                        }
                        return res;
                    }
                    Ok(SemanticSelector::ElementIndex(idx)) => {
                        let mut a = json!({
                            "index": idx,
                            "background_preferred": background_preferred
                        });
                        if let Some(o) = obs_id {
                            a["observation_id"] = json!(o);
                        }
                        if let Some(w) = window {
                            a["window"] = w.clone();
                        }
                        return call_tool_single("invoke_element", &a).await;
                    }
                    Ok(SemanticSelector::DesktopTarget(target)) => {
                        if let Some(sid) = session_id {
                            if window.is_none()
                                && target.role.is_none()
                                && target.container.is_none()
                            {
                                return call_tool_single(
                                    "browser_click",
                                    &json!({ "session_id": sid, "selector": sel_str }),
                                )
                                .await;
                            }
                        }
                        let mut a = json!({
                            "target": target_to_json(&target),
                            "background_preferred": background_preferred
                        });
                        if let Some(w) = window {
                            a["window"] = w.clone();
                        }
                        let res = call_tool_single("invoke_control", &a).await;
                        if is_err(&res) && self_heal {
                            if let Some(healed) = try_heal_desktop_click(
                                sel_str,
                                &target,
                                step,
                                window,
                                background_preferred,
                            )
                            .await
                            {
                                return healed;
                            }
                        }
                        return res;
                    }
                    Err(e) => return tool_err(e),
                }
            }
            if let Some(idx) = step["element_index"]
                .as_u64()
                .or_else(|| step["index"].as_u64())
            {
                let mut a = json!({
                    "index": idx,
                    "background_preferred": background_preferred
                });
                if let Some(o) = obs_id {
                    a["observation_id"] = json!(o);
                }
                if let Some(w) = window {
                    a["window"] = w.clone();
                }
                return call_tool_single("invoke_element", &a).await;
            }
            if let (Some(x), Some(y)) = (step["x"].as_i64(), step["y"].as_i64()) {
                return call_tool_single(
                    "click",
                    &json!({
                        "x": x,
                        "y": y,
                        "right": step["right"].as_bool().unwrap_or(false),
                        "double": step["double"].as_bool().unwrap_or(false),
                    }),
                )
                .await;
            }
            tool_err(
                "`click`/`invoke` step needs `selector`, `ref_id`, `element_index`, or `x`/`y`",
            )
        }
        "type" | "set_value" => {
            if let Some(ref_id) = step["ref_id"].as_str() {
                let sid = session_id.unwrap_or("default");
                let mut a = json!({ "session_id": sid, "ref_id": ref_id });
                if let Some(se) = step["secret_env"].as_str() {
                    a["secret_env"] = json!(se);
                } else if let Some(t) = step["text"].as_str().or_else(|| step["value"].as_str()) {
                    a["text"] = json!(t);
                }
                return call_tool_single("browser_type", &a).await;
            }
            if let Some(sel_str) = step["selector"].as_str() {
                match parse_semantic_selector(sel_str) {
                    Ok(SemanticSelector::BrowserRef(r)) => {
                        let sid = session_id.unwrap_or("default");
                        let mut a = json!({ "session_id": sid, "ref_id": r });
                        if let Some(se) = step["secret_env"].as_str() {
                            a["secret_env"] = json!(se);
                        } else if let Some(t) =
                            step["text"].as_str().or_else(|| step["value"].as_str())
                        {
                            a["text"] = json!(t);
                        }
                        return call_tool_single("browser_type", &a).await;
                    }
                    Ok(SemanticSelector::BrowserCss(s)) | Ok(SemanticSelector::BrowserText(s)) => {
                        let sid = session_id.unwrap_or("default");
                        let mut a = json!({ "session_id": sid, "selector": s });
                        if let Some(se) = step["secret_env"].as_str() {
                            a["secret_env"] = json!(se);
                        } else if let Some(t) =
                            step["text"].as_str().or_else(|| step["value"].as_str())
                        {
                            a["text"] = json!(t);
                        }
                        return call_tool_single("browser_type", &a).await;
                    }
                    Ok(SemanticSelector::ElementIndex(idx)) => {
                        let (payload, safe_label) = match resolve_step_secret_text(step) {
                            Ok(v) => v,
                            Err(e) => return e,
                        };
                        let mut a = json!({
                            "index": idx,
                            "text": payload,
                            "background_preferred": background_preferred
                        });
                        if let Some(o) = obs_id {
                            a["observation_id"] = json!(o);
                        }
                        if let Some(w) = window {
                            a["window"] = w.clone();
                        }
                        let res = call_tool_single("set_element_value", &a).await;
                        return redact_if_secret(step, res, &safe_label);
                    }
                    Ok(SemanticSelector::DesktopTarget(target)) => {
                        if let Some(sid) = session_id {
                            if window.is_none()
                                && target.role.is_none()
                                && target.container.is_none()
                            {
                                let mut a = json!({ "session_id": sid, "selector": sel_str });
                                if let Some(se) = step["secret_env"].as_str() {
                                    a["secret_env"] = json!(se);
                                } else if let Some(t) =
                                    step["text"].as_str().or_else(|| step["value"].as_str())
                                {
                                    a["text"] = json!(t);
                                }
                                return call_tool_single("browser_type", &a).await;
                            }
                        }
                        let (payload, safe_label) = match resolve_step_secret_text(step) {
                            Ok(v) => v,
                            Err(e) => return e,
                        };
                        let mut a = json!({
                            "target": target_to_json(&target),
                            "text": payload,
                        });
                        if let Some(w) = window {
                            a["window"] = w.clone();
                        }
                        let mut res = call_tool_single("set_control_text", &a).await;
                        if is_err(&res) && self_heal {
                            if let Some(healed) =
                                try_heal_desktop_type(sel_str, &target, &payload, step, window)
                                    .await
                            {
                                res = healed;
                            }
                        }
                        return redact_if_secret(step, res, &safe_label);
                    }
                    Err(e) => return tool_err(e),
                }
            }
            let (payload, safe_label) = match resolve_step_secret_text(step) {
                Ok(v) => v,
                Err(e) => return e,
            };
            if let Some(idx) = step["element_index"]
                .as_u64()
                .or_else(|| step["index"].as_u64())
            {
                let mut a = json!({
                    "index": idx,
                    "text": payload,
                    "background_preferred": background_preferred
                });
                if let Some(o) = obs_id {
                    a["observation_id"] = json!(o);
                }
                if let Some(w) = window {
                    a["window"] = w.clone();
                }
                let res = call_tool_single("set_element_value", &a).await;
                return redact_if_secret(step, res, &safe_label);
            }
            if let Some(win) = window {
                let res = call_tool_single(
                    "window_input",
                    &json!({
                        "window": win,
                        "text": payload,
                        "submit": step["submit"].as_bool().unwrap_or(false),
                    }),
                )
                .await;
                return redact_if_secret(step, res, &safe_label);
            }
            let res = call_tool_single("type_text", &json!({ "text": payload })).await;
            redact_if_secret(step, res, &safe_label)
        }
        "fill_form" => {
            let Some(fields) = step["fields"].as_array() else {
                return tool_err("`fill_form` step requires a `fields` array");
            };
            if fields.is_empty() {
                return tool_err("`fill_form` `fields` must not be empty");
            }
            // Browser batch form fill when a browser session is active and no desktop window overrides it.
            if let Some(sid) = session_id {
                if window.is_none() {
                    let res = call_tool_single(
                        "browser_fill_form",
                        &json!({
                            "session_id": sid,
                            "fields": fields,
                            "stop_on_error": step["stop_on_error"].as_bool().unwrap_or(true),
                        }),
                    )
                    .await;
                    if !is_err(&res) && step["submit"].as_bool().unwrap_or(false) {
                        let _ = call_tool_single("key", &json!({ "combo": "Return" })).await;
                    }
                    return res;
                }
            }
            // Desktop unified batch form fill: UIA ValuePattern first (background_preferred),
            // fallback to focus + type_text.
            let stop_on_error = step["stop_on_error"].as_bool().unwrap_or(true);
            let mut results = Vec::with_capacity(fields.len());
            let mut all_ok = true;
            for (fi, field) in fields.iter().enumerate() {
                let mut sub = field.clone();
                if let Some(obj) = sub.as_object_mut() {
                    obj.insert("op".into(), json!("set_value"));
                }
                let r = Box::pin(execute_flow_step(
                    "set_value",
                    &sub,
                    window,
                    session_id,
                    obs_id,
                    background_preferred,
                    self_heal,
                    extracted,
                    active_window,
                    active_session,
                ))
                .await;
                let ok = !is_err(&r);
                if !ok {
                    all_ok = false;
                }
                results.push(json!({
                    "field": fi,
                    "ok": ok,
                    "detail": result_text(&r),
                }));
                if !ok && stop_on_error {
                    break;
                }
            }
            if all_ok && step["submit"].as_bool().unwrap_or(false) {
                let _ = call_tool_single("key", &json!({ "combo": "Return" })).await;
            }
            let payload = json!({
                "ok": all_ok,
                "count": results.len(),
                "results": results,
            });
            if all_ok {
                tool_ok(payload)
            } else {
                tool_err(payload)
            }
        }
        "key" => {
            let Some(combo) = step["combo"].as_str() else {
                return tool_err("`key` step requires `combo`");
            };
            call_tool_single("key", &json!({ "combo": combo })).await
        }
        "scroll" => {
            let mut a = json!({
                "dx": step["dx"].as_i64().unwrap_or(0),
                "dy": step["dy"].as_i64().unwrap_or(-3),
            });
            if let (Some(x), Some(y)) = (step["x"].as_i64(), step["y"].as_i64()) {
                a["x"] = json!(x);
                a["y"] = json!(y);
            }
            call_tool_single("scroll", &a).await
        }
        "secondary" => {
            let mut a = step.clone();
            if let Some(o) = obs_id {
                if a.get("observation_id").is_none() {
                    a["observation_id"] = json!(o);
                }
            }
            if let Some(w) = window {
                if a.get("window").is_none() {
                    a["window"] = w.clone();
                }
            }
            a["background_preferred"] = json!(background_preferred);
            call_tool_single("perform_secondary_action", &a).await
        }
        "clipboard_set" => {
            let (payload, safe_label) = match resolve_step_secret_text(step) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let res = call_tool_single("clipboard_set", &json!({ "text": payload })).await;
            redact_if_secret(step, res, &safe_label)
        }
        "clipboard_get" => {
            let res = call_tool_single("clipboard_get", &json!({})).await;
            if !is_err(&res) {
                let key = step["save_as"].as_str().unwrap_or("clipboard").to_string();
                extracted.insert(key, json!(result_text(&res)));
            }
            res
        }
        "extract" => {
            let save_as = step["save_as"].as_str().unwrap_or("data").to_string();
            let res = if let Some(sid) = session_id {
                call_tool_single(
                    "browser_extract",
                    &json!({
                        "session_id": sid,
                        "mode": step["mode"].as_str().unwrap_or("tables"),
                        "selectors": step.get("selectors").cloned().unwrap_or(Value::Null),
                        "limit": step["limit"].as_u64().unwrap_or(20),
                    }),
                )
                .await
            } else if let Some(win) = window {
                call_tool_single(
                    "window_state",
                    &json!({
                        "window": win,
                        "include_screenshot": false,
                        "include_text": true,
                        "disable_diffing": true,
                    }),
                )
                .await
            } else {
                tool_err("`extract` step requires either `session_id` or `window`")
            };
            if !is_err(&res) {
                let txt = result_text(&res);
                let val = serde_json::from_str::<Value>(&txt).unwrap_or_else(|_| json!(txt));
                extracted.insert(save_as, val);
            }
            res
        }
        "wait_for" => execute_wait_for(step, window, session_id).await,
        "if_dialog" | "confirm_dialog" => {
            execute_if_dialog(step, window, background_preferred).await
        }
        "assert" => execute_assert(step, window, session_id).await,
        "sub_goal" => execute_sub_goal(step, window, session_id, background_preferred).await,
        "annotate" => execute_annotate(step).await,
        other => tool_err(format!("unsupported flow op `{other}`")),
    }
}

/// Draw or clear click-through, capture-immune screen annotations (`box`, `circle`,
/// `arrow`, `step`, `card`, or `clear`). Snaps `selector: "index:N"` to the
/// observed control's rectangle and strictly blocks password fields or protected
/// credential-manager windows.
pub(super) async fn execute_annotate(step: &Value) -> Value {
    use cua_io::annotate_overlay::{
        clear_annotations, draw_annotations, parse_annotation_kind, validate_annotation_target,
        AnnotationItem,
    };

    let raw_kind = step["kind"]
        .as_str()
        .or_else(|| step["mode"].as_str())
        .unwrap_or("box")
        .trim()
        .to_ascii_lowercase();
    if raw_kind == "clear" || step["clear"].as_bool().unwrap_or(false) {
        clear_annotations();
        return tool_ok(json!({ "ok": true, "cleared": true, "active": 0 }));
    }

    let raw_items: Vec<Value> = if let Some(arr) = step["items"].as_array() {
        arr.clone()
    } else {
        vec![step.clone()]
    };

    let mut built = Vec::with_capacity(raw_items.len());
    for entry in &raw_items {
        let kind_str = entry["kind"].as_str().unwrap_or(raw_kind.as_str());
        let Some(kind) = parse_annotation_kind(kind_str) else {
            return tool_err(format!(
                "unsupported annotate kind `{kind_str}` (expected box, circle, arrow, step, card, or clear)"
            ));
        };

        let explicit_is_password = entry["is_password"].as_bool().unwrap_or(false);
        let app_hint = entry["app"]
            .as_str()
            .or_else(|| entry["window_title"].as_str())
            .unwrap_or("");
        if let Err(reason) = validate_annotation_target(explicit_is_password, app_hint) {
            return tool_err(reason);
        }

        let rect: (i32, i32, i32, i32) = if let Some(arr) = entry["rect"].as_array() {
            if arr.len() < 4 {
                return tool_err("`annotate.rect` must be [x, y, width, height]");
            }
            (
                arr[0].as_i64().unwrap_or(0) as i32,
                arr[1].as_i64().unwrap_or(0) as i32,
                arr[2].as_i64().unwrap_or(0) as i32,
                arr[3].as_i64().unwrap_or(0) as i32,
            )
        } else if let Some(sel) = entry["selector"].as_str() {
            let Some(idx) = sel
                .trim()
                .strip_prefix("index:")
                .or_else(|| sel.trim().strip_prefix('#'))
                .and_then(|s| s.parse::<usize>().ok())
            else {
                return tool_err(format!(
                    "annotate selector `{sel}` must be `index:N` or provide explicit `rect`"
                ));
            };
            let obs_id = entry["observation_id"]
                .as_str()
                .or_else(|| step["observation_id"].as_str());
            let node = if let Some(id) = obs_id {
                let Some(obs) = crate::observations::get(id) else {
                    return tool_err(format!("annotate observation `{id}` not found"));
                };
                match crate::observations::node_at(&obs, idx) {
                    Some((n, _)) => n,
                    None => {
                        return tool_err(format!(
                            "annotate selector `{sel}` not found in observation `{id}`"
                        ));
                    }
                }
            } else {
                return tool_err("missing observation_id for index:N selector");
            };
            let looks_password = node.name.to_ascii_lowercase().contains("password")
                || node.name.contains("密码")
                || node.automation_id.to_ascii_lowercase().contains("password");
            if let Err(reason) = validate_annotation_target(looks_password, &node.name) {
                return tool_err(reason);
            }
            node.rect
        } else {
            return tool_err(
                "`annotate` requires either `rect: [x,y,w,h]` or `selector: \"index:N\"`",
            );
        };

        let to_point = entry["to"].as_array().and_then(|a| {
            if a.len() >= 2 {
                Some((a[0].as_i64()? as i32, a[1].as_i64()? as i32))
            } else {
                None
            }
        });
        let label = entry["label"].as_str().unwrap_or("").trim().to_string();
        let step_number = entry["step_number"].as_u64().map(|n| n as u32);
        let color_rgb = entry["color_rgb"].as_u64().unwrap_or(0x10B981) as u32;

        built.push(AnnotationItem {
            kind,
            rect,
            to_point,
            label,
            step_number,
            color_rgb,
        });
    }

    match draw_annotations(built) {
        Ok(count) => tool_ok(json!({
            "ok": true,
            "annotated": count,
            "hint": "Press physical Esc or call annotate(kind=\"clear\") to clear."
        })),
        Err(e) => tool_err(e),
    }
}

/// In-process System 1 fast-brain loop (`op: "sub_goal"`).
///
/// Closes 1..=6 routine desktop (UIA `[index]`) or browser (CDP `[f0-N]`)
/// actions locally using text-only Top-50 candidate tables (zero screenshots).
/// Enforces `is_destructive_label` circuit-breaker, `abort_epoch` preemption,
/// and falls back cleanly to host System 2 on low confidence or 2 consecutive
/// `Unchanged` steps.
async fn execute_sub_goal(
    step: &Value,
    window: Option<&Value>,
    session_id: Option<&str>,
    background_preferred: bool,
) -> Value {
    use cua_engine_browser::system1::{decide_unified, System1Config, UnifiedSystem1Action};

    let goal = step["goal"]
        .as_str()
        .or_else(|| step["task"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(goal) = goal else {
        return tool_err("`sub_goal` requires non-empty `goal`");
    };
    if is_destructive_label(goal) {
        return tool_err(json!({
            "ok": false,
            "fallback_to_system2": true,
            "reason": "destructive_sub_goal_refused",
            "goal": goal,
        }));
    }

    let max_steps = step["max_steps"].as_u64().unwrap_or(5).clamp(1, 6) as usize;
    let threshold = step["threshold"].as_f64().unwrap_or(0.80);
    let override_model = step["model"].as_str();

    let Some(cfg) = System1Config::resolve_global(override_model, Some(threshold)) else {
        return tool_ok(json!({
            "ok": true,
            "fallback_to_system2": true,
            "reason": "system1_not_configured",
            "goal": goal,
            "steps_executed": [],
            "hint": "Set CUA_HUB_SYSTEM1_MODEL (and API key) to enable in-process System 1 fast-brain execution."
        }));
    };

    let http = reqwest::Client::new();
    let epoch0 = cua_io::supervise::global_state().abort_epoch();
    let mut history: Vec<String> = Vec::new();
    let mut executed: Vec<Value> = Vec::new();
    let mut consecutive_unchanged = 0usize;
    let mut latest_snapshot = String::new();

    for step_no in 0..max_steps {
        if cua_io::supervise::global_state().abort_epoch() != epoch0
            || cua_io::supervise::is_manual_hold()
        {
            return tool_ok(json!({
                "ok": true,
                "fallback_to_system2": true,
                "reason": "abort_epoch_preempted",
                "steps_executed": executed,
                "latest_snapshot": latest_snapshot,
            }));
        }

        // Gather compact Top-50 text-only candidates (zero screenshots).
        let snap_res = if let Some(sid) = session_id {
            call_tool_single(
                "browser_state",
                &json!({ "session_id": sid, "include_screenshot": false }),
            )
            .await
        } else if let Some(win) = window {
            call_tool_single(
                "window_state",
                &json!({
                    "window": win,
                    "include_screenshot": false,
                    "include_text": true,
                    "interactive_only": true,
                    "max_nodes": 50,
                }),
            )
            .await
        } else {
            return tool_err("`sub_goal` requires either `window` or `session_id`");
        };
        if is_err(&snap_res) {
            return tool_ok(json!({
                "ok": true,
                "fallback_to_system2": true,
                "reason": "observation_failed",
                "detail": result_text(&snap_res),
                "steps_executed": executed,
            }));
        }
        latest_snapshot = result_text(&snap_res);

        let Some(decision) = decide_unified(&http, &cfg, goal, &latest_snapshot, &history).await
        else {
            return tool_ok(json!({
                "ok": true,
                "fallback_to_system2": true,
                "reason": "low_confidence_or_model_fallback",
                "steps_executed": executed,
                "latest_snapshot": latest_snapshot,
            }));
        };

        match decision {
            UnifiedSystem1Action::Done { summary } => {
                return tool_ok(json!({
                    "ok": true,
                    "fallback_to_system2": false,
                    "summary": summary,
                    "steps_executed": executed,
                }));
            }
            UnifiedSystem1Action::Click { selector, label } => {
                if is_destructive_label(&label) || is_destructive_label(&selector) {
                    return tool_ok(json!({
                        "ok": true,
                        "fallback_to_system2": true,
                        "reason": "destructive_target_blocked",
                        "blocked_label": label,
                        "steps_executed": executed,
                        "latest_snapshot": latest_snapshot,
                    }));
                }
                let res = if let Some(sid) = session_id {
                    call_tool_single(
                        "browser_click",
                        &json!({ "session_id": sid, "selector": selector }),
                    )
                    .await
                } else {
                    let idx_opt = selector
                        .strip_prefix("index:")
                        .or_else(|| selector.strip_prefix('#'))
                        .and_then(|s| s.parse::<u64>().ok());
                    if let Some(idx) = idx_opt {
                        call_tool_single(
                            "invoke_element",
                            &json!({
                                "window": window,
                                "index": idx,
                                "background_preferred": background_preferred,
                            }),
                        )
                        .await
                    } else {
                        call_tool_single(
                            "invoke_control",
                            &json!({
                                "window": window,
                                "name": selector,
                                "background_preferred": background_preferred,
                            }),
                        )
                        .await
                    }
                };
                let detail = result_text(&res);
                let ok = !is_err(&res);
                history.push(format!("step {step_no}: click({selector}) -> ok={ok}"));
                executed.push(
                    json!({ "op": "click", "selector": selector, "ok": ok, "detail": detail }),
                );
                if detail.contains("effect=unchanged") {
                    consecutive_unchanged += 1;
                    if consecutive_unchanged >= 2 {
                        return tool_ok(json!({
                            "ok": true,
                            "fallback_to_system2": true,
                            "reason": "consecutive_unchanged",
                            "steps_executed": executed,
                            "latest_snapshot": latest_snapshot,
                        }));
                    }
                } else {
                    consecutive_unchanged = 0;
                }
            }
            UnifiedSystem1Action::Type {
                selector,
                text,
                label,
            } => {
                if is_destructive_label(&label) || is_destructive_label(&selector) {
                    return tool_ok(json!({
                        "ok": true,
                        "fallback_to_system2": true,
                        "reason": "destructive_target_blocked",
                        "blocked_label": label,
                        "steps_executed": executed,
                        "latest_snapshot": latest_snapshot,
                    }));
                }
                let res = if let Some(sid) = session_id {
                    call_tool_single(
                        "browser_type",
                        &json!({ "session_id": sid, "selector": selector, "text": text }),
                    )
                    .await
                } else if let Some(idx) = selector
                    .strip_prefix("index:")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    call_tool_single(
                        "set_element_value",
                        &json!({
                            "window": window,
                            "index": idx,
                            "text": text,
                            "background_preferred": background_preferred,
                        }),
                    )
                    .await
                } else {
                    call_tool_single("type_text", &json!({ "text": text })).await
                };
                let detail = result_text(&res);
                let ok = !is_err(&res);
                history.push(format!("step {step_no}: type({selector}) -> ok={ok}"));
                executed.push(
                    json!({ "op": "type", "selector": selector, "ok": ok, "detail": detail }),
                );
                consecutive_unchanged = 0;
            }
            UnifiedSystem1Action::Key { combo } => {
                let res = call_tool_single("send_key", &json!({ "combo": combo })).await;
                let detail = result_text(&res);
                let ok = !is_err(&res);
                history.push(format!("step {step_no}: key({combo}) -> ok={ok}"));
                executed.push(json!({ "op": "key", "combo": combo, "ok": ok, "detail": detail }));
            }
        }
    }

    tool_ok(json!({
        "ok": true,
        "fallback_to_system2": true,
        "reason": "max_steps_reached",
        "steps_executed": executed,
        "latest_snapshot": latest_snapshot,
    }))
}

fn redact_if_secret(step: &Value, res: Value, safe_label: &str) -> Value {
    if step["secret_env"].as_str().is_none() {
        return res;
    }
    if !is_err(&res) {
        return tool_ok(json!({ "ok": true, "note": format!("injected {safe_label}") }));
    }
    // Underlying input tools may echo typed text or UIA readback values in their
    // failure text. Never forward those error payloads for secret_env inputs.
    tool_err(format!(
        "{safe_label} failed (error and readback details redacted for secret_env)"
    ))
}

async fn execute_wait_for(step: &Value, window: Option<&Value>, session_id: Option<&str>) -> Value {
    if let Some(ms) = step["ms"].as_u64() {
        let clamped = ms.min(MAX_WAIT_MS);
        tokio::time::sleep(std::time::Duration::from_millis(clamped)).await;
        return tool_ok(json!({ "ok": true, "waited_ms": clamped }));
    }
    let timeout_ms = step["timeout_ms"]
        .as_u64()
        .unwrap_or(5_000)
        .min(MAX_WAIT_MS);
    let poll_ms = step["poll_ms"].as_u64().unwrap_or(150).clamp(50, 1_000);
    let started = Instant::now();

    if step["change"].as_bool() == Some(true) {
        if let Some(win) = window {
            return call_tool_single(
                "wait_for_change",
                &json!({ "window": win, "timeout_ms": timeout_ms }),
            )
            .await;
        }
    }

    loop {
        let check = evaluate_condition(step, window, session_id).await;
        if check.0 {
            return tool_ok(json!({
                "ok": true,
                "matched": true,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "detail": check.1,
            }));
        }
        if started.elapsed().as_millis() as u64 >= timeout_ms {
            return tool_err(json!({
                "ok": false,
                "error": {
                    "code": "wait_timeout",
                    "message": format!("wait_for timed out after {timeout_ms}ms: {}", check.1),
                    "retry": true
                }
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(poll_ms)).await;
    }
}

/// Choose the highest-priority owned modal/child dialog from candidate windows.
/// Prefers a focused non-minimized popup matching `title_contains` (if specified).
fn pick_matching_dialog<'a>(
    candidates: &'a [cua_io::WindowInfo],
    title_contains: Option<&str>,
) -> Option<&'a cua_io::WindowInfo> {
    let needle = title_contains
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let mut matching: Vec<&cua_io::WindowInfo> = candidates
        .iter()
        .filter(|w| !w.minimized && w.width > 1 && w.height > 1)
        .filter(|w| match &needle {
            Some(q) => w.title.to_lowercase().contains(q) || w.app.to_lowercase().contains(q),
            None => true,
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    matching.sort_by_key(|w| std::cmp::Reverse(w.focused));
    matching.into_iter().next()
}

/// Anticipatory conditional dialog handler (`if_dialog` / `confirm_dialog`):
/// Polls briefly for an owned modal/confirmation popup. If present, confirms or
/// dismisses it via keyboard (`combo`, default `Return`) or semantic `selector`.
/// If no popup appears within `timeout_ms`, safely skips without leaking stray keys!
async fn execute_if_dialog(
    step: &Value,
    window: Option<&Value>,
    background_preferred: bool,
) -> Value {
    let timeout_ms = step["timeout_ms"].as_u64().unwrap_or(900).clamp(50, 15_000);
    let poll_ms = step["poll_ms"].as_u64().unwrap_or(90).clamp(40, 500);
    let title_contains = step["title_contains"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let text_contains = step["text_contains"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let combo = step["combo"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Return");
    let selector = step["selector"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let main_win = window.and_then(|w| resolve_window_arg(w).ok());
    let started = Instant::now();

    loop {
        let candidates = match &main_win {
            Some(w) => cua_io::related_windows(w.pid, w.id, 8).unwrap_or_default(),
            None => match title_contains {
                Some(q) => cua_io::list_windows(Some(q), false).unwrap_or_default(),
                None => Vec::new(),
            },
        };

        if let Some(popup) = pick_matching_dialog(&candidates, title_contains) {
            let text_ok = match &text_contains {
                Some(needle) => cua_engine_access::snapshot_window(
                    popup.id,
                    &popup.app,
                    &popup.title,
                    popup.pid,
                    120,
                    8,
                )
                .map(|snap| snap.to_text().to_lowercase().contains(needle))
                .unwrap_or(false),
                None => true,
            };

            if text_ok {
                if let Some(sel_str) = selector {
                    let parsed = match parse_semantic_selector(sel_str) {
                        Ok(SemanticSelector::DesktopTarget(t)) => t,
                        Ok(_) => {
                            return tool_err(format!(
                                "`if_dialog` selector `{sel_str}` must be a desktop target"
                            ))
                        }
                        Err(e) => return tool_err(e),
                    };
                    let res = call_tool_single(
                        "invoke_control",
                        &json!({
                            "window": popup.id,
                            "target": target_to_json(&parsed),
                            "background_preferred": background_preferred,
                        }),
                    )
                    .await;
                    if is_err(&res) {
                        return res;
                    }
                    return tool_ok(json!({
                        "ok": true,
                        "dialog_found": true,
                        "dialog_id": popup.id,
                        "dialog_title": popup.title,
                        "action": format!("invoke:{sel_str}"),
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                    }));
                }

                if !popup.focused {
                    let _ = cua_engine_access::focus_window(popup.id);
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                }
                let res = call_tool_single("key", &json!({ "combo": combo })).await;
                if is_err(&res) {
                    return res;
                }
                return tool_ok(json!({
                    "ok": true,
                    "dialog_found": true,
                    "dialog_id": popup.id,
                    "dialog_title": popup.title,
                    "action": format!("key:{combo}"),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                }));
            }
        }

        if started.elapsed().as_millis() as u64 >= timeout_ms {
            return tool_ok(json!({
                "ok": true,
                "dialog_found": false,
                "skipped": true,
                "elapsed_ms": started.elapsed().as_millis() as u64,
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(poll_ms)).await;
    }
}

/// Parse optional top-level `auto_dialogs` setting on `run_flow`:
/// - omitted / `true`: consult persistent `data/dialog-rules.json` (zero cost when empty)
/// - `false`: disable automatic dialog handling
/// - array of inline rule objects: validated up front against `FORBIDDEN_APPS` and
///   `is_high_risk_dialog`, combined with persistent rules.
fn parse_auto_dialogs_config(
    args: &Value,
) -> std::result::Result<(bool, Vec<cua_core::security::DialogRule>), String> {
    use cua_core::security::{is_forbidden_app, is_high_risk_dialog, DialogAutoAction, DialogRule};

    match args.get("auto_dialogs") {
        None | Some(Value::Null) | Some(Value::Bool(true)) => Ok((true, Vec::new())),
        Some(Value::Bool(false)) => Ok((false, Vec::new())),
        Some(Value::Array(items)) => {
            let mut rules = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let app = item["app"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("auto_dialogs[{idx}] requires non-empty string `app`")
                    })?;
                let title_contains = item["title_contains"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("auto_dialogs[{idx}] requires non-empty string `title_contains`")
                    })?;
                let text_contains = item["text_contains"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if is_forbidden_app(app, title_contains) {
                    return Err(format!(
                        "auto_dialogs[{idx}] refused: `{app}` is in FORBIDDEN_APPS"
                    ));
                }
                if is_high_risk_dialog(title_contains, text_contains.as_deref().unwrap_or("")) {
                    return Err(format!(
                        "auto_dialogs[{idx}] refused: matches high-risk destructive/financial/auth keywords"
                    ));
                }
                let selector = item["selector"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let combo = item["combo"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let action = match (selector, combo) {
                    (Some(_), Some(_)) => {
                        return Err(format!(
                            "auto_dialogs[{idx}] cannot specify both `selector` and `combo`"
                        ))
                    }
                    (Some(sel), None) => {
                        parse_semantic_selector(sel)
                            .map_err(|e| format!("auto_dialogs[{idx}] invalid selector: {e}"))?;
                        DialogAutoAction::ClickSelector {
                            selector: sel.to_string(),
                        }
                    }
                    (None, c) => DialogAutoAction::Key {
                        combo: c.unwrap_or("Return").to_string(),
                    },
                };
                let id = item["id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("inline-{idx}"));
                rules.push(DialogRule {
                    id,
                    app: app.to_ascii_lowercase(),
                    title_contains: title_contains.to_string(),
                    text_contains,
                    action,
                    expires_at: None,
                });
            }
            Ok((true, rules))
        }
        Some(_) => {
            Err("`auto_dialogs` must be a boolean or an array of dialog rule objects".into())
        }
    }
}

/// Pure matcher evaluating candidate rules against a popup's app/title/body.
/// Returns `Err("high_risk_dialog")` when the dialog contains destructive/financial/auth
/// keywords so callers can explicitly surface the block instead of silently ignoring it.
#[cfg(test)]
fn select_matching_auto_dialog_rule<'a>(
    rules: &'a [cua_core::security::DialogRule],
    app: &str,
    title: &str,
    body: &str,
    now_secs: u64,
) -> std::result::Result<Option<&'a cua_core::security::DialogRule>, &'static str> {
    if cua_core::security::is_forbidden_app(app, title) {
        return Err("forbidden_app");
    }
    if cua_core::security::is_high_risk_dialog(title, body) {
        return Err("high_risk_dialog");
    }
    Ok(rules.iter().find(|r| r.matches(app, title, body, now_secs)))
}

async fn execute_assert(step: &Value, window: Option<&Value>, session_id: Option<&str>) -> Value {
    let (matched, detail) = evaluate_condition(step, window, session_id).await;
    if matched {
        tool_ok(json!({ "ok": true, "asserted": true, "detail": detail }))
    } else {
        tool_err(json!({
            "ok": false,
            "error": {
                "code": "assertion_failed",
                "message": detail,
                "retry": false
            }
        }))
    }
}

async fn evaluate_condition(
    step: &Value,
    window: Option<&Value>,
    session_id: Option<&str>,
) -> (bool, String) {
    if let Some(win_query) = step["window_exists"].as_str() {
        let res = call_tool_single("list_windows", &json!({ "filter": win_query })).await;
        let txt = result_text(&res);
        let found = !is_err(&res) && txt.to_lowercase().contains(&win_query.to_lowercase());
        return (
            found,
            if found {
                format!("window matching `{win_query}` is present")
            } else {
                format!("no window matching `{win_query}`")
            },
        );
    }

    if let Some(url_sub) = step["url_contains"].as_str() {
        let sid = session_id.unwrap_or("default");
        let res = call_tool_single(
            "browser_state",
            &json!({ "session_id": sid, "include_screenshot": false, "max_ax": 0 }),
        )
        .await;
        let txt = result_text(&res);
        let parsed = serde_json::from_str::<Value>(&txt).ok();
        let url = parsed
            .as_ref()
            .and_then(|v| v["url"].as_str())
            .unwrap_or_default();
        let ok = !is_err(&res) && url.to_lowercase().contains(&url_sub.to_lowercase());
        return (
            ok,
            format!("current url `{url}` vs expected substring `{url_sub}`"),
        );
    }

    if let Some(ctrl_sel) = step["control"]
        .as_str()
        .or_else(|| step["control_exists"].as_str())
    {
        match parse_semantic_selector(ctrl_sel) {
            Ok(SemanticSelector::DesktopTarget(target)) => {
                let res = call_tool_single(
                    "find_control",
                    &json!({ "target": target_to_json(&target) }),
                )
                .await;
                let ok = !is_err(&res);
                return (
                    ok,
                    if ok {
                        format!("control `{ctrl_sel}` found")
                    } else {
                        format!("control `{ctrl_sel}` not found: {}", result_text(&res))
                    },
                );
            }
            Ok(other) => {
                return (
                    false,
                    format!("unsupported control selector kind: {other:?}"),
                );
            }
            Err(e) => return (false, e),
        }
    }

    if let Some(needle) = step["text"]
        .as_str()
        .or_else(|| step["text_contains"].as_str())
    {
        if let Some(sid) = session_id {
            let res = call_tool_single(
                "browser_extract",
                &json!({ "session_id": sid, "mode": "text", "limit": 50 }),
            )
            .await;
            let txt = result_text(&res);
            let ok = !is_err(&res) && txt.to_lowercase().contains(&needle.to_lowercase());
            return (
                ok,
                if ok {
                    format!("browser page contains `{needle}`")
                } else {
                    format!("browser page does not contain `{needle}` yet")
                },
            );
        }
        if let Some(win) = window {
            let win_id = window_arg_id(win).or_else(|| resolve_window_arg(win).ok().map(|w| w.id));
            if let Some(id) = win_id {
                let res = call_tool_single(
                    "window_state",
                    &json!({
                        "window": id,
                        "include_screenshot": false,
                        "include_text": true,
                        "disable_diffing": true,
                    }),
                )
                .await;
                let txt = result_text(&res);
                let ok = !is_err(&res) && txt.to_lowercase().contains(&needle.to_lowercase());
                return (
                    ok,
                    if ok {
                        format!("window {id} contains `{needle}`")
                    } else {
                        format!("window {id} does not contain `{needle}` yet")
                    },
                );
            }
        }
        return (
            false,
            format!("checking text `{needle}` requires `window` or `session_id`"),
        );
    }

    (
        false,
        "condition requires one of: `ms`, `change`, `text`/`text_contains`, `control`/`control_exists`, `url_contains`, `window_exists`".to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_env_error_branch_is_redacted_and_keeps_error_flag() {
        let step = json!({"secret_env": "CUA_TEST_SECRET"});
        let res = tool_err("typing failed; readback was CuaSecret_123456 near target");
        let redacted = redact_if_secret(&step, res, "secret field password");
        assert!(
            is_err(&redacted),
            "redacted failure must remain isError=true"
        );
        let text = result_text(&redacted);
        assert!(!text.contains("CuaSecret_123456"), "secret leaked: {text}");
        assert!(
            text.contains("redacted for secret_env"),
            "unexpected text: {text}"
        );
    }

    #[test]
    fn secret_env_success_and_non_secret_error_paths_behave_as_expected() {
        let secret_step = json!({"secret_env": "CUA_TEST_SECRET"});
        let ok_res = redact_if_secret(
            &secret_step,
            tool_ok(json!({"ok": true, "echo": "CuaSecret_123456"})),
            "secret field password",
        );
        assert!(!is_err(&ok_res));
        assert!(!result_text(&ok_res).contains("CuaSecret_123456"));

        let plain_step = json!({"text": "ordinary"});
        let plain_err = redact_if_secret(&plain_step, tool_err("plain failure detail"), "field");
        assert!(is_err(&plain_err));
        assert_eq!(result_text(&plain_err), "plain failure detail");
    }

    #[test]
    fn parse_semantic_selector_handles_browser_and_desktop_forms() {
        assert_eq!(
            parse_semantic_selector("ref:f0-42").unwrap(),
            SemanticSelector::BrowserRef("f0-42".into())
        );
        assert_eq!(
            parse_semantic_selector("css:#login button.primary").unwrap(),
            SemanticSelector::BrowserCss("#login button.primary".into())
        );
        assert_eq!(
            parse_semantic_selector("text=Submit Order").unwrap(),
            SemanticSelector::BrowserText("text=Submit Order".into())
        );
        assert_eq!(
            parse_semantic_selector("index:17").unwrap(),
            SemanticSelector::ElementIndex(17)
        );
        assert_eq!(
            parse_semantic_selector("role:Button && name:保存 && container:设置 && nth:1").unwrap(),
            SemanticSelector::DesktopTarget(Target {
                name: "保存".into(),
                role: Some("Button".into()),
                nth: Some(1),
                container: Some("设置".into()),
            })
        );
        assert_eq!(
            parse_semantic_selector("id:SubmitBtn").unwrap(),
            SemanticSelector::DesktopTarget(Target::by_name("id:SubmitBtn"))
        );
        assert!(parse_semantic_selector("   ").is_err());
        assert!(parse_semantic_selector("index:abc").is_err());
    }

    #[tokio::test]
    async fn run_flow_validates_before_executing_and_supports_hitl_pause_resume() {
        let _guard = super::super::chain::TEST_GLOBAL_LOCK.lock().await;
        super::super::chain::reset_concurrency_state();
        let bad = run_flow(&json!({
            "steps": [
                { "op": "wait_for", "ms": 1 },
                { "op": "nonexistent_op" }
            ]
        }))
        .await;
        assert_eq!(bad["isError"], true);
        assert!(result_text(&bad).contains("unsupported op"));

        // Valid flow with wait + pause_for_human + trailing wait.
        let paused = run_flow(&json!({
            "settle_ms": 0,
            "steps": [
                { "op": "wait_for", "ms": 1 },
                { "op": "pause_for_human", "reason": "Complete 2FA login" },
                { "op": "wait_for", "ms": 1 }
            ]
        }))
        .await;
        assert_eq!(paused["isError"], false);
        let parsed: Value = serde_json::from_str(&result_text(&paused)).unwrap();
        assert_eq!(parsed["paused"], true);
        let token = parsed["resume_token"].as_str().unwrap().to_string();
        assert!(has_paused_flow(&token));

        let resumed = resume_flow(&json!({ "resume_token": token })).await;
        assert_eq!(resumed["isError"], false);
        let resumed_json: Value = serde_json::from_str(&result_text(&resumed)).unwrap();
        assert_eq!(resumed_json["ok"], true);
        assert_eq!(resumed_json["ran"], 1);
    }

    #[tokio::test]
    async fn run_flow_enforces_max_steps_limit() {
        let steps: Vec<Value> = (0..=MAX_FLOW_STEPS)
            .map(|_| json!({ "op": "wait_for", "ms": 1 }))
            .collect();
        let res = run_flow(&json!({ "steps": steps })).await;
        assert_eq!(res["isError"], true);
        assert!(result_text(&res).contains("at most"));
    }

    #[test]
    fn local_self_heal_heals_stale_id_via_anchor_and_blocks_destructive_controls() {
        let mk_node = |role: &str, name: &str, id: &str| cua_engine_access::UiNode {
            index: 0,
            depth: 1,
            control_type: role.into(),
            name: name.into(),
            automation_id: id.into(),
            rect: (20, 20, 80, 30),
            signature: String::new(),
            value: String::new(),
            actions: Vec::new(),
            focused: false,
            selected: false,
            checked: None,
        };

        // Case 1: AutomationId changed from `btn_save_v1` to `btn_save_v2`, label changed `"Save"` -> `"Save (Ctrl+S)"`.
        let stale_target = Target {
            name: "id:btn_save_v1".into(),
            role: Some("Button".into()),
            nth: None,
            container: Some("OldToolbar".into()),
        };
        let anchor = json!({
            "role": "Button",
            "name": "Save",
            "automation_id": "btn_save_v1"
        });
        let live_nodes = vec![
            mk_node("Button", "Cancel", "btn_cancel"),
            mk_node("Button", "Save (Ctrl+S)", "btn_save_v2"),
            mk_node("Button", "Delete File", "btn_delete"),
        ];
        let (_, healed) = rank_desktop_heal_candidate(&stale_target, Some(&anchor), &live_nodes)
            .expect("should heal onto Save (Ctrl+S)");
        assert_eq!(healed.name, "id:btn_save_v2");
        assert_eq!(healed.role.as_deref(), Some("Button"));

        // Case 2: Destructive safety guard — searching for `"File"` must NEVER heal onto `"Delete File"`.
        let file_target = Target::by_name("File");
        let dangerous_only = vec![mk_node("Button", "Delete File", "btn_delete")];
        assert!(
            rank_desktop_heal_candidate(&file_target, None, &dangerous_only).is_none(),
            "must refuse fuzzy-healing onto a destructive Delete button"
        );

        // Case 3: Window-relative coordinate recovery shifts cleanly when window moves.
        let moved_win = cua_io::WindowInfo {
            id: 7,
            pid: 99,
            app: "notepad".into(),
            title: "Notepad".into(),
            x: 500,
            y: 300,
            width: 800,
            height: 600,
            minimized: false,
            focused: true,
        };
        let step = json!({
            "op": "click",
            "rel_xy": [120, 45],
            "fallback_xy": [220, 145]
        });
        assert_eq!(
            resolve_healed_xy(&step, Some(&moved_win)),
            Some(((620, 345), "window_rel_xy"))
        );

        // Case 4: Browser AX candidate healing recovers shifted ref_id while blocking destructive buttons.
        let cands = vec![
            json!({ "ref_id": "f0-88", "role": "button", "name": "Export Report" }),
            json!({ "ref_id": "f0-99", "role": "button", "name": "Delete Account" }),
        ];
        assert_eq!(
            rank_browser_heal_candidate(
                Some("ref:f0-12"),
                Some(&json!({ "role": "button", "name": "Export" })),
                &cands
            ),
            Some("f0-88".to_string())
        );
        assert!(rank_browser_heal_candidate(
            Some("ref:f0-12"),
            Some(&json!({ "role": "button", "name": "Account" })),
            &cands
        )
        .is_none());
    }

    #[test]
    fn if_dialog_supported_and_picks_focused_matching_popup() {
        assert!(is_supported_op("if_dialog"));
        assert!(is_supported_op("confirm_dialog"));

        let unfocused = cua_io::WindowInfo {
            id: 101,
            pid: 50,
            app: "eplan".into(),
            title: "Save Changes".into(),
            x: 200,
            y: 200,
            width: 360,
            height: 180,
            minimized: false,
            focused: false,
        };
        let focused = cua_io::WindowInfo {
            id: 102,
            pid: 50,
            app: "eplan".into(),
            title: "Confirm Overwrite".into(),
            x: 240,
            y: 240,
            width: 320,
            height: 160,
            minimized: false,
            focused: true,
        };

        let dialogs = [unfocused, focused];

        // Focused dialog wins when no title filter is provided.
        let picked = pick_matching_dialog(&dialogs, None).unwrap();
        assert_eq!(picked.id, 102);

        // Title filter narrows strictly to matching popup.
        let filtered = pick_matching_dialog(&dialogs, Some("save")).unwrap();
        assert_eq!(filtered.id, 101);

        // Non-matching filter returns None so no stray Return key is leaked.
        assert!(pick_matching_dialog(&dialogs, Some("Print")).is_none());
        assert!(pick_matching_dialog(&[], None).is_none());
    }

    #[test]
    fn extracted_template_interpolation_resolves_data_fields_and_blocks_control_fields() {
        let mut extracted = HashMap::new();
        extracted.insert("clipboard".into(), json!("ORD-2026-88"));
        extracted.insert(
            "order".into(),
            json!({
                "ok": true,
                "data": {
                    "items": [{ "sku": "PLC-1200", "qty": 4 }]
                }
            }),
        );

        let step = json!({
            "op": "type",
            "selector": "{{extracted.clipboard}}",
            "url": "https://example.com/{{extracted.clipboard}}",
            "combo": "{{extracted.clipboard}}",
            "text": "Order {{extracted.clipboard}} -> {{extracted.order.data.items.0.sku}} x{{extracted.order.data.items.0.qty}}",
            "text_contains": "{{extracted.clipboard}}",
            "fields": [
                { "selector": "#sku", "text": "{{extracted.order.data.items.0.sku}}" },
                { "selector": "#pw", "secret_env": "APP_PASS", "text": "{{extracted.clipboard}}" }
            ]
        });

        let resolved = interpolate_extracted_step(&step, &extracted).unwrap();
        // Safe data fields are interpolated.
        assert_eq!(resolved["text"], "Order ORD-2026-88 -> PLC-1200 x4");
        assert_eq!(resolved["text_contains"], "ORD-2026-88");
        assert_eq!(resolved["fields"][0]["text"], "PLC-1200");
        // Control-flow, navigation, hotkey, and secret_env fields are strictly untouched.
        assert_eq!(resolved["selector"], "{{extracted.clipboard}}");
        assert_eq!(
            resolved["url"],
            "https://example.com/{{extracted.clipboard}}"
        );
        assert_eq!(resolved["combo"], "{{extracted.clipboard}}");
        assert_eq!(resolved["fields"][1]["text"], "{{extracted.clipboard}}");

        // Unresolved template errors cleanly rather than silently typing placeholder text.
        let missing = json!({ "op": "type", "text": "ID={{extracted.nonexistent}}" });
        let err = interpolate_extracted_step(&missing, &extracted).unwrap_err();
        assert!(err.contains("extracted.nonexistent"), "{err}");
    }

    #[test]
    fn compact_step_timings_omits_zero_fields() {
        let zero = cua_core::state::StepTimings::default();
        assert!(compact_step_timings(&zero).is_none());

        let partial = cua_core::state::StepTimings {
            inject_ms: 17,
            settle_ms: 40,
            ..Default::default()
        };
        assert_eq!(
            compact_step_timings(&partial),
            Some(json!({ "inject_ms": 17, "settle_ms": 40 }))
        );
    }

    #[test]
    fn auto_dialogs_config_accepts_benign_and_blocks_high_risk_and_forbidden() {
        // Default / bool forms.
        let (use_store, inline) = parse_auto_dialogs_config(&json!({})).unwrap();
        assert!(use_store && inline.is_empty());
        let (use_store_off, inline_off) =
            parse_auto_dialogs_config(&json!({ "auto_dialogs": false })).unwrap();
        assert!(!use_store_off && inline_off.is_empty());

        // Benign inline rule parses cleanly.
        let (use_store_arr, rules) = parse_auto_dialogs_config(&json!({
            "auto_dialogs": [
                {
                    "id": "sync-ok",
                    "app": "EPLAN.exe",
                    "title_contains": "Update Device List",
                    "text_contains": "sync",
                    "combo": "Return"
                }
            ]
        }))
        .unwrap();
        assert!(use_store_arr);
        assert_eq!(rules.len(), 1);

        // Matches benign dialog, blocks if body contains high-risk keywords.
        let hit = select_matching_auto_dialog_rule(
            &rules,
            "eplan",
            "Update Device List",
            "Ready to sync local parts?",
            100,
        )
        .unwrap();
        assert!(hit.is_some());

        let blocked = select_matching_auto_dialog_rule(
            &rules,
            "eplan",
            "Update Device List",
            "警告：继续将删除全部工程文件！",
            100,
        );
        assert_eq!(blocked, Err("high_risk_dialog"));

        // High-risk or forbidden inline rules are rejected up front.
        assert!(parse_auto_dialogs_config(&json!({
            "auto_dialogs": [
                { "app": "eplan", "title_contains": "确认删除" }
            ]
        }))
        .is_err());
        assert!(parse_auto_dialogs_config(&json!({
            "auto_dialogs": [
                { "app": "1Password", "title_contains": "Notice" }
            ]
        }))
        .is_err());
    }
}
