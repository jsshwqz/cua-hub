//! Multi-step `then` action chains, external-input concurrency guard, and `resume_chain`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::{json, Value};

use super::audit::record_mcp_audit;
use super::call_tool_single;
use super::protocol::{tool_defs, tool_err};
use super::tools_desktop::{required_str, window_arg_id};
use crate::{elements, observations};

/// minutes, and are what a chain is meant to replace: letting one of them be a
/// step would hide a whole agent loop inside a single call, with no intermediate
/// state left for the caller to see or stop.
pub(super) const NON_CHAINABLE: [&str; 20] = [
    "run_task",
    "orchestrate",
    "browser_task",
    "browser_batch_extract",
    "start_task",
    "task_status",
    "task_cancel",
    "resume_task",
    "replay_run",
    "list_runs",
    "resume_chain",
    "pointer_control",
    "sense",
    "run_flow",
    "extract",
    "browser",
    "skill",
    "human",
    "app_fast",
    "raw",
];

/// A longer sequence belongs in a planned task. Past this many actions the
/// caller has almost certainly lost track of what the screen looks like.
pub(super) const MAX_CHAIN_STEPS: usize = 12;

/// Pause between steps, so the previous action has landed before the next one
/// is aimed at it. A click that has to bring a window forward already waits for
/// the activation itself, so this stays short.
pub(super) const DEFAULT_SETTLE_MS: u64 = 120;
pub(super) const MAX_SETTLE_MS: u64 = 5_000;

/// Bind a step back to the observation the caller already read. The whole chain
/// is planned against one screen state, so repeating the token on every step
/// would only give it more chances to be mistyped.
pub(super) const INHERITED_KEYS: [&str; 2] = ["observation_id", "window"];

pub(super) fn chainable(tool: &str) -> bool {
    !NON_CHAINABLE.contains(&tool) && !super::super_tools::SUPER_TOOL_NAMES.contains(&tool)
}

/// A validated `then` sequence. Validation happens before anything runs, so a
/// typo in step seven costs the machine nothing instead of performing six
/// actions and then failing.
pub(super) struct ChainPlan {
    /// Head tool arguments, with the chain controls removed.
    pub(super) head: Value,
    pub(super) steps: Vec<(String, Value)>,
    pub(super) settle_ms: u64,
    /// `Some(object)` is sent to `window_state` after the chain; `None` means
    /// the caller asked for the trace only.
    pub(super) observe: Option<Value>,
    pub(super) stop_on_unchanged: bool,
}

pub(super) fn plan_chain(name: &str, args: &Value) -> std::result::Result<ChainPlan, Value> {
    if !chainable(name) {
        return Err(tool_err(format!(
            "`{name}` plans with a model and can run for minutes, so it cannot carry `then`. \
             Chain primitives instead, or call it on its own."
        )));
    }
    let Some(steps) = args["then"].as_array() else {
        return Err(tool_err(
            "`then` must be an array of objects shaped { \"do\": \"<tool>\", ...that tool's arguments }",
        ));
    };
    if steps.len() > MAX_CHAIN_STEPS {
        return Err(tool_err(format!(
            "`then` allows at most {MAX_CHAIN_STEPS} steps, got {}; split the work or use run_task",
            steps.len()
        )));
    }
    let known: Vec<String> = tool_defs()
        .as_array()
        .map(|defs| {
            defs.iter()
                .filter_map(|d| d["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut parsed = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        let Some(tool) = step["do"].as_str() else {
            return Err(tool_err(format!(
                "chain step {i} needs a string `do` naming the tool to run"
            )));
        };
        if !known.iter().any(|name| name == tool) {
            return Err(tool_err(format!(
                "chain step {i} names `{tool}`, which is not a tool; check tools/list"
            )));
        }
        if !chainable(tool) {
            return Err(tool_err(format!(
                "chain step {i} is `{tool}`, which plans with a model and can run for minutes; \
                 it cannot be a step"
            )));
        }
        if step.get("then").is_some() {
            return Err(tool_err(format!(
                "chain step {i} (`{tool}`) carries its own `then`; a chain is flat, so list the \
                 actions in order instead"
            )));
        }
        let Some(mut map) = step.as_object().cloned() else {
            return Err(tool_err(format!("chain step {i} must be an object")));
        };
        map.remove("do");
        parsed.push((tool.to_string(), Value::Object(map)));
    }

    let mut head = args.as_object().cloned().unwrap_or_default();
    head.remove("then");
    head.remove("settle_ms");
    head.remove("observe");
    head.remove("stop_on_unchanged");

    let observe = match &args["observe"] {
        Value::Bool(false) => None,
        Value::Object(object) => Some(Value::Object(object.clone())),
        _ => Some(json!({})),
    };
    Ok(ChainPlan {
        head: Value::Object(head),
        steps: parsed,
        settle_ms: args["settle_ms"]
            .as_u64()
            .unwrap_or(DEFAULT_SETTLE_MS)
            .min(MAX_SETTLE_MS),
        observe,
        stop_on_unchanged: args["stop_on_unchanged"].as_bool().unwrap_or(false),
    })
}

pub(super) fn inherit_from(step: &mut Value, head: &Value) {
    let Some(map) = step.as_object_mut() else {
        return;
    };
    for key in INHERITED_KEYS {
        if map.contains_key(key) {
            continue;
        }
        if let Some(value) = head.get(key).filter(|v| !v.is_null()) {
            map.insert(key.to_string(), value.clone());
        }
    }
}

/// The window to re-read once the chain is done: the last one any part of the
/// chain named, directly or through the observation token it referenced.
pub(super) fn chain_window(parts: impl IntoIterator<Item = Value>) -> Option<u32> {
    parts.into_iter().fold(None, |found, args| {
        if let Some(id) = window_arg_id(&args["window"]) {
            return Some(id);
        }
        match args["observation_id"].as_str().and_then(observations::get) {
            Some(obs) => Some(obs.window_id),
            None => found,
        }
    })
}

/// One line of the consolidated answer: text kept, images counted and dropped.
/// The caller reads the screen once, at the end of the chain — that is the round
/// trip this saves.
pub(super) fn step_record(tool: &str, result: &Value) -> Value {
    let mut texts = Vec::new();
    let mut images = 0usize;
    if let Some(parts) = result["content"].as_array() {
        for part in parts {
            match part["type"].as_str() {
                Some("text") => {
                    if let Some(text) = part["text"].as_str() {
                        texts.push(text.to_string());
                    }
                }
                Some("image") => images += 1,
                _ => {}
            }
        }
    }
    let mut record = json!({
        "do": tool,
        "ok": !result["isError"].as_bool().unwrap_or(false),
        "detail": texts.join("\n"),
    });
    if images > 0 {
        record["images_dropped"] = json!(images);
    }
    record
}

/// Maximum cursor drift (in physical pixels) tolerated between chain steps
/// before we treat the movement as external (non-agent) user mouse activity.
pub(super) const EXTERNAL_CURSOR_TOLERANCE_PX: i32 = 6;

pub(super) static NEXT_PAUSE_ID: AtomicU64 = AtomicU64::new(1);
pub(super) static LAST_AGENT_CURSOR: Mutex<Option<(i32, i32)>> = Mutex::new(None);
pub(super) static EXTERNAL_INPUT_EVENTS: Mutex<Option<HashMap<usize, String>>> = Mutex::new(None);
pub(super) static PAUSED_CHAINS: Mutex<Option<HashMap<String, PausedChain>>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub(super) struct PausedChain {
    pub(super) token: String,
    pub(super) window_id: Option<u32>,
    pub(super) all_steps: Vec<(String, Value)>,
    pub(super) stopped_at: usize,
    pub(super) last_verified_step: Option<usize>,
    pub(super) settle_ms: u64,
    pub(super) observe: Option<Value>,
    pub(super) stop_on_unchanged: bool,
}

pub(super) fn record_agent_cursor(expected: (i32, i32)) {
    let actual = cua_io::cursor_position().ok().unwrap_or(expected);
    if let Ok(mut guard) = LAST_AGENT_CURSOR.lock() {
        *guard = Some(actual);
    }
}

/// Signal that non-agent mouse or keyboard input was observed before `step_index`.
#[allow(dead_code)]
pub fn notify_external_input(step_index: usize, detail: impl Into<String>) {
    if let Ok(mut guard) = EXTERNAL_INPUT_EVENTS.lock() {
        guard
            .get_or_insert_with(Default::default)
            .insert(step_index, detail.into());
    }
}

#[cfg(test)]
pub(crate) static TEST_GLOBAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(super) fn reset_concurrency_state() {
    cua_io::supervise::global_state().reset_running();
    let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Agent);
    if let Ok(mut g) = LAST_AGENT_CURSOR.lock() {
        *g = None;
    }
    if let Ok(mut g) = EXTERNAL_INPUT_EVENTS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
    if let Ok(mut g) = PAUSED_CHAINS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
}

/// Whether a chain step uses the physical mouse pointer (and therefore cursor
/// drift checks between steps are meaningful instead of false positives on
/// pure UIA/CDP/clipboard steps).
fn step_uses_physical_pointer(tool: &str) -> bool {
    matches!(
        tool,
        "click" | "window_input" | "move" | "drag" | "scroll" | "mouse_down" | "mouse_up"
    )
}

/// Check whether non-agent mouse or keyboard input occurred before `step_index`.
pub(super) fn check_external_user_activity(
    step_index: usize,
    step_args: &Value,
    baseline_cursor: Option<(i32, i32)>,
) -> Option<String> {
    if cua_io::supervise::is_manual_hold() {
        return Some("human holds control (manual_hold active)".to_string());
    }
    if let Some(reason) = step_args["external_input_detected"].as_str() {
        return Some(reason.to_string());
    }
    if step_args["external_input_detected"].as_bool() == Some(true) {
        return Some("external mouse/keyboard activity reported before step".to_string());
    }
    if let Ok(mut guard) = EXTERNAL_INPUT_EVENTS.lock() {
        if let Some(reason) = guard
            .as_mut()
            .and_then(|map| map.remove(&step_index).or_else(|| map.remove(&usize::MAX)))
        {
            return Some(reason);
        }
    }
    if let Some((bx, by)) = baseline_cursor {
        if let Ok((cx, cy)) = cua_io::cursor_position() {
            let dx = (cx - bx).abs();
            let dy = (cy - by).abs();
            if dx > EXTERNAL_CURSOR_TOLERANCE_PX || dy > EXTERNAL_CURSOR_TOLERANCE_PX {
                return Some(format!(
                    "non-agent mouse movement detected before step {step_index}: cursor moved from ({bx},{by}) to ({cx},{cy})"
                ));
            }
        }
    }
    None
}

/// Determine whether a completed step produced a verified effect on the target.
///
/// Only steps with an explicit verified state change (`effect=changed`, readback
/// `state` from `perform_secondary_action`, or explicit `"verified_effect": true`)
/// advance `last_verified_step`. Steps that report `effect=unchanged`,
/// `effect=unverifiable`, or unverified blind input do NOT count as verified, so a
/// resumed chain will re-run from the last verified step rather than blindly
/// continuing from where it paused.
pub(super) fn step_has_verified_effect(tool: &str, step_args: &Value, result: &Value) -> bool {
    if result["isError"].as_bool().unwrap_or(false) {
        return false;
    }
    if let Some(explicit) = step_args["verified_effect"].as_bool() {
        return explicit;
    }
    if let Some(parts) = result["content"].as_array() {
        for part in parts {
            if let Some(text) = part["text"].as_str() {
                if text.contains("effect=unchanged") || text.contains("effect=unverifiable") {
                    return false;
                }
                if text.contains("effect=changed") {
                    return true;
                }
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if parsed["verified_effect"].as_bool() == Some(false) {
                        return false;
                    }
                    if parsed["verified_effect"].as_bool() == Some(true) {
                        return true;
                    }
                    if tool == "perform_secondary_action"
                        && parsed["ok"].as_bool() == Some(true)
                        && !parsed["state"].is_null()
                    {
                        return true;
                    }
                }
            }
        }
    }
    matches!(
        tool,
        "window_state"
            | "control_state"
            | "screen_info"
            | "list_windows"
            | "clipboard_get"
            | "clipboard_set"
    )
}

pub(super) fn store_paused_chain(paused: PausedChain) {
    if let Ok(mut guard) = PAUSED_CHAINS.lock() {
        guard
            .get_or_insert_with(Default::default)
            .insert(paused.token.clone(), paused);
    }
}

pub(super) fn take_paused_chain(token: &str) -> Option<PausedChain> {
    PAUSED_CHAINS
        .lock()
        .ok()
        .and_then(|mut guard| guard.as_mut()?.remove(token))
}

pub(super) async fn resume_paused_chain_with<F, Fut>(args: &Value, exec: F) -> Value
where
    F: FnMut(String, Value) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let token = match required_str(args, "resume_token") {
        Ok(t) => t,
        Err(e) => return e,
    };
    let Some(paused) = take_paused_chain(&token) else {
        return tool_err(json!({
            "ok": false,
            "error": {
                "code": "invalid_resume_token",
                "message": format!("no paused chain found for resume_token `{token}`"),
                "retry": false,
            }
        }));
    };

    // Resume strictly from the step after `last_verified_step`, never blindly
    // from `stopped_at` when an unverified step ran in between.
    let resume_from = paused.last_verified_step.map(|s| s + 1).unwrap_or(0);
    let win_id = paused
        .window_id
        .or_else(|| window_arg_id(&args["window"]))
        .unwrap_or(0);

    // Always take a brand-new observation (`disable_diffing: true`) before
    // resuming so indices and control states are freshly resolved.
    let fresh_obs_id = if let Some(raw_nodes) = args.get("fresh_nodes") {
        let nodes: Vec<cua_engine_access::UiNode> =
            serde_json::from_value(raw_nodes.clone()).unwrap_or_default();
        let target_win = if win_id == 0 { 1 } else { win_id };
        let mut snap = cua_engine_access::UiSnapshot {
            nodes: nodes.clone(),
            truncated: false,
            unreadable: Vec::new(),
        };
        let parts = vec![elements::TreePart {
            window_id: target_win,
            title: "resumed".to_string(),
            related: false,
            snapshot: &mut snap,
        }];
        let _ = elements::observe_group(target_win, parts, true);
        let indexed_nodes = snap.nodes;
        let node_windows = vec![target_win; indexed_nodes.len()];
        observations::record(observations::Observation {
            id: observations::next_id(),
            window_id: target_win,
            hash: None,
            shots: Vec::new(),
            nodes: indexed_nodes,
            node_windows,
        })
    } else if win_id != 0 {
        let obs_call = call_tool_single(
            "window_state",
            &json!({
                "window": win_id,
                "disable_diffing": true,
                "include_screenshot": false,
                "include_text": true,
            }),
        )
        .await;
        obs_call["content"]
            .as_array()
            .and_then(|parts| parts.first())
            .and_then(|p| p["text"].as_str())
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .and_then(|v| v["observation_id"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                observations::record(observations::Observation {
                    id: observations::next_id(),
                    window_id: win_id,
                    hash: None,
                    shots: Vec::new(),
                    nodes: Vec::new(),
                    node_windows: Vec::new(),
                })
            })
    } else {
        observations::record(observations::Observation {
            id: observations::next_id(),
            window_id: 0,
            hash: None,
            shots: Vec::new(),
            nodes: Vec::new(),
            node_windows: Vec::new(),
        })
    };

    execute_chain_sequence_opts(
        paused.all_steps,
        resume_from,
        paused.last_verified_step,
        paused.settle_ms,
        paused.observe,
        paused.window_id,
        Some(paused.stopped_at),
        Some(fresh_obs_id),
        paused.stop_on_unchanged,
        exec,
    )
    .await
}

/// Dispatch a tool call. Without `then` this is exactly the single tool, so no
/// existing caller changes behaviour. With `then`, the head action and every
/// step run in order on this machine and one consolidated result comes back:
/// a per-step trace, then a single observation of where things ended up.
///
/// If non-agent mouse or keyboard activity is detected before any step, the
/// chain immediately pauses, reports `stopped_at` and `last_verified_step`, and
/// returns a `resume_token` that `resume_chain` uses to take a fresh observation
/// and resume strictly from `last_verified_step + 1`.
pub(super) async fn call_tool(name: &str, args: &Value) -> Value {
    call_tool_with(
        name,
        args,
        |t, a| async move { call_tool_single(&t, &a).await },
    )
    .await
}

pub(super) async fn call_tool_with<F, Fut>(name: &str, args: &Value, mut exec: F) -> Value
where
    F: FnMut(String, Value) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    if name == "resume_chain" {
        if let Some(tok) = args["resume_token"].as_str() {
            if super::flow::has_paused_flow(tok) {
                let res = super::flow::resume_flow(args).await;
                record_mcp_audit(name, args, &res);
                return res;
            }
        }
        let res = resume_paused_chain_with(args, exec).await;
        record_mcp_audit(name, args, &res);
        return res;
    }
    if args.get("then").is_none() {
        return exec(name.to_string(), args.clone()).await;
    }
    let plan = match plan_chain(name, args) {
        Ok(plan) => plan,
        Err(e) => {
            record_mcp_audit(name, args, &e);
            return e;
        }
    };

    let mut all_steps: Vec<(String, Value)> = Vec::with_capacity(plan.steps.len() + 1);
    all_steps.push((name.to_string(), plan.head.clone()));
    for (tool, step_args) in &plan.steps {
        let mut inherited = step_args.clone();
        inherit_from(&mut inherited, &plan.head);
        all_steps.push((tool.clone(), inherited));
    }

    let window = chain_window(all_steps.iter().map(|(_, a)| a.clone()));
    let res = execute_chain_sequence_opts(
        all_steps,
        0,
        None,
        plan.settle_ms,
        plan.observe,
        window,
        None,
        None,
        plan.stop_on_unchanged,
        exec,
    )
    .await;
    record_mcp_audit(name, args, &res);
    res
}

pub(super) fn step_is_unchanged(result: &Value) -> bool {
    if let Some(parts) = result["content"].as_array() {
        for part in parts {
            if let Some(text) = part["text"].as_str() {
                if text.contains("effect=unchanged") {
                    return true;
                }
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if parsed["effect"].as_str() == Some("unchanged") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn extract_result_url_host(result: &Value) -> Option<String> {
    let parts = result["content"].as_array()?;
    for part in parts {
        let Some(text) = part["text"].as_str() else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        if let Some(url) = parsed["url"].as_str() {
            if let Some(rest) = url.split("://").nth(1) {
                let host = rest.split(['/', '?', '#']).next().unwrap_or("");
                if !host.is_empty() {
                    return Some(host.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// Detect unexpected focus window changes or unexpected cross-origin URL jumps
/// between steps in a deterministic `then` chain.
pub(super) fn check_chain_focus_or_url_drift(
    expected_window: Option<u32>,
    active_window: Option<u32>,
    expected_host: Option<&str>,
    current_host: Option<&str>,
) -> Option<String> {
    if let (Some(exp), Some(act)) = (expected_window, active_window) {
        if exp != 0 && act != 0 && exp != act {
            return Some(format!(
                "focus drifted from window {exp} to foreground window {act}"
            ));
        }
    }
    if let (Some(exp_h), Some(cur_h)) = (expected_host, current_host) {
        if !exp_h.is_empty() && !cur_h.is_empty() && !exp_h.eq_ignore_ascii_case(cur_h) {
            return Some(format!(
                "browser navigation drifted from host `{exp_h}` to `{cur_h}`"
            ));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_chain_sequence_opts<F, Fut>(
    all_steps: Vec<(String, Value)>,
    start_index: usize,
    initial_last_verified: Option<usize>,
    settle_ms: u64,
    observe: Option<Value>,
    window: Option<u32>,
    resumed_from_stopped_at: Option<usize>,
    fresh_observation_id: Option<String>,
    stop_on_unchanged: bool,
    mut exec: F,
) -> Value
where
    F: FnMut(String, Value) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    struct ChainBusyGuard;
    impl Drop for ChainBusyGuard {
        fn drop(&mut self) {
            cua_io::supervise::global_state().set_agent_busy(false);
        }
    }
    let global_takeover = cua_io::supervise::global_state();
    let epoch0 = global_takeover.abort_epoch();
    global_takeover.set_agent_busy(true);
    let _chain_busy_guard = ChainBusyGuard;

    let planned = all_steps.len();
    let mut trace: Vec<Value> = Vec::with_capacity(planned.saturating_sub(start_index));
    let mut failure: Option<(usize, String)> = None;
    let mut paused_info: Option<(usize, String, String)> = None;
    let mut last_verified_step: Option<usize> = initial_last_verified;
    let mut baseline_cursor: Option<(i32, i32)> = None;
    let mut baseline_url_host: Option<String> = None;

    for (idx, (tool, raw_step_args)) in all_steps.iter().enumerate().skip(start_index) {
        if global_takeover.abort_epoch() != epoch0 {
            let token = format!("pause-{}", NEXT_PAUSE_ID.fetch_add(1, Ordering::Relaxed));
            store_paused_chain(PausedChain {
                token: token.clone(),
                window_id: window,
                all_steps: all_steps.clone(),
                stopped_at: idx,
                last_verified_step,
                settle_ms,
                observe: observe.clone(),
                stop_on_unchanged,
            });
            paused_info = Some((idx, "abort_epoch_preempted".to_string(), token));
            break;
        }

        if idx > start_index && settle_ms > 0 {
            if step_uses_physical_pointer(tool) {
                baseline_cursor = LAST_AGENT_CURSOR
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .or_else(|| cua_io::cursor_position().ok());
            } else {
                baseline_cursor = None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(settle_ms)).await;
        }

        let effective_cursor = if step_uses_physical_pointer(tool) {
            baseline_cursor
        } else {
            None
        };
        if let Some(activity) = check_external_user_activity(idx, raw_step_args, effective_cursor) {
            let token = format!("pause-{}", NEXT_PAUSE_ID.fetch_add(1, Ordering::Relaxed));
            store_paused_chain(PausedChain {
                token: token.clone(),
                window_id: window,
                all_steps: all_steps.clone(),
                stopped_at: idx,
                last_verified_step,
                settle_ms,
                observe: observe.clone(),
                stop_on_unchanged,
            });
            paused_info = Some((idx, activity, token));
            break;
        }

        let mut step_args = raw_step_args.clone();
        if let Some(fresh_obs) = &fresh_observation_id {
            if let Some(map) = step_args.as_object_mut() {
                if map.contains_key("observation_id") {
                    map.insert("observation_id".to_string(), json!(fresh_obs));
                }
            }
        }

        let result = exec(tool.clone(), step_args.clone()).await;
        let mut rec = step_record(tool, &result);
        rec["step"] = json!(idx);
        let verified = step_has_verified_effect(tool, &step_args, &result);
        rec["verified_effect"] = json!(verified);
        trace.push(rec);

        if result["isError"].as_bool().unwrap_or(false) {
            failure = Some((idx, error_text(&result)));
            break;
        }
        if stop_on_unchanged && step_is_unchanged(&result) {
            failure = Some((
                idx,
                format!("chain stopped at step {idx} (`{tool}`): effect=unchanged with stop_on_unchanged=true"),
            ));
            break;
        }
        if let Some(step_host) = extract_result_url_host(&result) {
            if matches!(
                tool.as_str(),
                "browser_navigate" | "browser_open" | "tab_new"
            ) {
                baseline_url_host = Some(step_host);
            } else if let Some(ref exp_host) = baseline_url_host {
                if let Some(drift) = check_chain_focus_or_url_drift(
                    None,
                    None,
                    Some(exp_host.as_str()),
                    Some(step_host.as_str()),
                ) {
                    failure = Some((
                        idx,
                        format!("chain stopped at step {idx} (`{tool}`): {drift}"),
                    ));
                    break;
                }
            } else {
                baseline_url_host = Some(step_host);
            }
        }
        if verified {
            last_verified_step = Some(idx);
        }
        baseline_cursor = LAST_AGENT_CURSOR.lock().ok().and_then(|g| *g);
    }

    if let Some((stopped_at, activity, token)) = paused_info {
        let resume_from = last_verified_step.map(|s| s + 1).unwrap_or(0);
        let summary = json!({
            "ok": false,
            "paused": true,
            "pause_reason": "external_input_detected",
            "activity": activity,
            "ran": trace.len(),
            "planned": planned,
            "stopped_at": stopped_at,
            "last_verified_step": last_verified_step,
            "resume_from_step": resume_from,
            "resume_token": token,
            "chain": trace,
            "next": format!(
                "paused at step {stopped_at} due to non-agent input; call resume_chain with resume_token to take a fresh observation and resume from step {resume_from} (after last_verified_step {:?})",
                last_verified_step
            ),
        });
        return json!({
            "content": [{ "type": "text", "text": summary.to_string() }],
            "isError": true,
        });
    }

    let mut summary = json!({
        "ok": failure.is_none(),
        "ran": trace.len(),
        "planned": planned,
        // 0 is the tool named in this call; steps are numbered from 1.
        "stopped_at": failure.as_ref().map(|(at, _)| *at),
        "last_verified_step": last_verified_step,
        "chain": trace,
    });
    if let Some(prev_stop) = resumed_from_stopped_at {
        summary["resumed"] = json!(true);
        summary["resumed_from_step"] = json!(start_index);
        summary["previous_stopped_at"] = json!(prev_stop);
    }
    if let Some(obs_id) = &fresh_observation_id {
        summary["fresh_observation_id"] = json!(obs_id);
    }
    if let Some((_, message)) = &failure {
        summary["error"] = json!(message);
        summary["next"] = json!(
            "the actions before stopped_at really happened; read the observation below before retrying"
        );
    }

    let mut content = vec![json!({ "type": "text", "text": summary.to_string() })];
    if let Some(obs_args) = &observe {
        match window {
            Some(id) => {
                let mut args = obs_args.clone();
                let map = args.as_object_mut();
                if let Some(map) = map {
                    map.entry("window".to_string()).or_insert(json!(id));
                    map.entry("include_screenshot".to_string())
                        .or_insert(json!(false));
                    map.entry("include_text".to_string()).or_insert(json!(true));
                }
                let observation = call_tool_single("window_state", &args).await;
                if let Some(parts) = observation["content"].as_array() {
                    content.extend(parts.iter().cloned());
                }
            }
            None => content.push(json!({
                "type": "text",
                "text": json!({
                    "observation_skipped": "this chain named no window and no observation_id, \
                                            so there is nothing to re-read; pass one of them, or \
                                            set observe:false"
                })
                .to_string(),
            })),
        }
    }
    json!({ "content": content, "isError": failure.is_some() })
}

pub(super) fn error_text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or("action failed")
        .to_string()
}
