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

static NEXT_FLOW_PAUSE_ID: AtomicU64 = AtomicU64::new(1);
static PAUSED_FLOWS: Mutex<Option<HashMap<String, PausedFlow>>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub struct PausedFlow {
    pub token: String,
    pub window: Option<Value>,
    pub session_id: Option<String>,
    pub background_preferred: bool,
    pub settle_ms: u64,
    pub steps: Vec<Value>,
    pub next_index: usize,
    pub reason: String,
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

fn target_to_json(target: &Target) -> Value {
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
    let _ = prev_reason;
    run_flow(&resume_args).await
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
    let settle_ms = args["settle_ms"]
        .as_u64()
        .unwrap_or(DEFAULT_FLOW_SETTLE_MS)
        .min(MAX_FLOW_SETTLE_MS);
    let observe_after = args["observe_after"].as_bool().unwrap_or(false);

    // Pre-validate every step's `op` / `do` so a typo in step 10 never executes steps 0..9.
    for (i, step) in steps_arr.iter().enumerate() {
        let Some(op) = step_op(step) else {
            return tool_err(format!("step {i} must specify a string `op` (or `do`)"));
        };
        if !is_supported_op(&op) {
            return tool_err(format!(
                "step {i} has unsupported op `{op}`; supported: focus, click, invoke, type, set_value, fill_form, key, secondary, navigate, wait_for, assert, extract, clipboard_set, clipboard_get, pause_for_human"
            ));
        }
        if let Some(sel) = step["selector"].as_str() {
            if let Err(e) = parse_semantic_selector(sel) {
                return tool_err(format!("step {i} invalid selector: {e}"));
            }
        }
    }

    let started = Instant::now();
    let mut ledger_steps: Vec<Value> = Vec::with_capacity(steps_arr.len());
    let mut extracted: HashMap<String, Value> = HashMap::new();
    let mut verified_effects: usize = 0;
    let mut failed: Option<(usize, String)> = None;
    let mut active_window = default_window.clone();
    let mut active_session = default_session_id.clone();

    for (idx, step) in steps_arr.iter().enumerate() {
        // Respect human control ownership immediately before every step.
        if cua_io::supervise::is_manual_hold() {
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
                steps: steps_arr.clone(),
                next_index: idx,
                reason: "control_held_by_human".to_string(),
            });
            return tool_err(json!({
                "ok": false,
                "paused": true,
                "pause_reason": "control_held_by_human",
                "stopped_at": idx,
                "ran": ledger_steps.len(),
                "planned": steps_arr.len(),
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "verified_effects": verified_effects,
                "resume_token": token,
                "steps": ledger_steps,
                "extracted": extracted,
                "next": "Human currently holds control (Ctrl+Alt+M to switch back); call human(action=\"resume_chain\", resume_token=...) to continue."
            }));
        }

        if idx > 0 && settle_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(settle_ms)).await;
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

        if op == "pause_for_human" {
            let reason = step["reason"]
                .as_str()
                .unwrap_or("Human assistance requested (CAPTCHA / login / confirmation)")
                .to_string();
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
                steps: steps_arr.clone(),
                next_index: idx + 1,
                reason: reason.clone(),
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

        let res = execute_flow_step(
            &op,
            step,
            step_win.as_ref(),
            step_sid.as_deref(),
            step_obs.as_deref(),
            step_bg,
            &mut extracted,
            &mut active_window,
            &mut active_session,
        )
        .await;

        let ok = !is_err(&res);
        let detail = result_text(&res);
        if ok && (detail.contains("effect=changed") || detail.contains("\"ok\":true")) {
            verified_effects += 1;
        }
        let compact_detail: String = detail.chars().take(280).collect();
        ledger_steps.push(json!({
            "step": idx,
            "op": op,
            "ok": ok,
            "detail": compact_detail,
        }));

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
            | "secondary"
            | "navigate"
            | "wait_for"
            | "assert"
            | "extract"
            | "clipboard_set"
            | "clipboard_get"
            | "pause_for_human"
    )
}

#[allow(clippy::too_many_arguments)]
async fn execute_flow_step(
    op: &str,
    step: &Value,
    window: Option<&Value>,
    session_id: Option<&str>,
    obs_id: Option<&str>,
    background_preferred: bool,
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
                return call_tool_single(
                    "browser_click",
                    &json!({ "session_id": sid, "ref_id": ref_id }),
                )
                .await;
            }
            if let Some(sel_str) = step["selector"].as_str() {
                match parse_semantic_selector(sel_str) {
                    Ok(SemanticSelector::BrowserRef(r)) => {
                        let sid = session_id.unwrap_or("default");
                        return call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "ref_id": r }),
                        )
                        .await;
                    }
                    Ok(SemanticSelector::BrowserCss(css)) => {
                        let sid = session_id.unwrap_or("default");
                        return call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "selector": css }),
                        )
                        .await;
                    }
                    Ok(SemanticSelector::BrowserText(txt)) => {
                        let sid = session_id.unwrap_or("default");
                        return call_tool_single(
                            "browser_click",
                            &json!({ "session_id": sid, "selector": txt }),
                        )
                        .await;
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
                        return call_tool_single("invoke_control", &a).await;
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
                        let res = call_tool_single("set_control_text", &a).await;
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
        "assert" => execute_assert(step, window, session_id).await,
        other => tool_err(format!("unsupported flow op `{other}`")),
    }
}

fn redact_if_secret(step: &Value, res: Value, safe_label: &str) -> Value {
    if step["secret_env"].as_str().is_some() && !is_err(&res) {
        return tool_ok(json!({ "ok": true, "note": format!("injected {safe_label}") }));
    }
    res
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
            &json!({ "session_id": sid, "include_screenshot": false, "max_ax": 10 }),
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
}
