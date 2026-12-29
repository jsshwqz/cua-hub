//! High-density 8-tool MCP facade (`--tools super`, `CUA_HUB_TOOLS=super`).
//!
//! Collapses 50+ fine-grained desktop/browser/control tools into 8 orthogonal
//! tools (schema budget <=9,000 compact chars, ~2.1k tokens) while keeping `--tools core` and
//! `--tools all` 100% backward-compatible.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::call_tool_single_inner;
use super::flow;
use super::protocol::{tool_err, tool_ok};
use crate::skill_compiler;

pub const SUPER_TOOL_NAMES: &[&str] = &[
    "sense", "run_flow", "extract", "browser", "skill", "human", "app_fast", "raw",
];

/// Compact schemas for the 8 orthogonal `--tools super` tools.
pub fn super_tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "sense",
            "description": "Text-First perception (`desktop`, `window`, `browser`, `screen`). Large trees auto-spill to `data/snapshots/`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["desktop", "window", "browser", "screen"], "default": "window" },
                    "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                    "app": { "type": "string", "description": "App selector (alias of window)" },
                    "session_id": { "type": "string", "default": "default" },
                    "include_screenshot": { "type": "boolean", "default": false },
                    "include_related": { "type": "boolean", "default": false },
                    "interactive_only": { "type": "boolean", "default": false },
                    "container": { "type": "string" },
                    "filter": { "type": "string" },
                    "root_ref": { "type": "string" },
                    "query": { "type": "string" },
                    "include_minimized": { "type": "boolean", "default": false },
                    "disable_diffing": { "type": "boolean", "default": false },
                    "max_nodes": { "type": "integer", "default": 200 },
                    "depth": { "type": "integer", "default": 12 }
                }
            }
        }),
        json!({
            "name": "run_flow",
            "description": "Run 1-30 deterministic desktop/browser steps in ONE call (`focus`, `click`, `invoke`, `type`, `set_value`, `fill_form`, `key`, `if_dialog`, `secondary`, `navigate`, `wait_for`, `assert`, `extract`, `clipboard_set`, `clipboard_get`, `sub_goal`, `pause_for_human`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                    "session_id": { "type": "string" },
                    "observation_id": { "type": "string" },
                    "background_preferred": { "type": "boolean", "default": true },
                    "self_heal": { "type": "boolean", "default": true },
                    "auto_dialogs": { "oneOf": [{ "type": "boolean" }, { "type": "array" }] },
                    "settle_ms": { "type": "integer", "default": 60 },
                    "observe_after": { "type": "boolean", "default": false },
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 30,
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": { "type": "string" },
                                "goal": { "type": "string" },
                                "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                                "observation_id": { "type": "string" },
                                "element_index": { "type": "integer" },
                                "selector": { "type": "string" },
                                "ref_id": { "type": "string" },
                                "x": { "type": "number" },
                                "y": { "type": "number" },
                                "dx": { "type": "integer" },
                                "dy": { "type": "integer" },
                                "right": { "type": "boolean" },
                                "double": { "type": "boolean" },
                                "text": { "type": "string" },
                                "secret_env": { "type": "string" },
                                "combo": { "type": "string" },
                                "submit": { "type": "boolean" },
                                "url": { "type": "string" },
                                "fields": { "type": "array" },
                                "rel_xy": { "type": "array" },
                                "fallback_xy": { "type": "array" },
                                "mode": { "type": "string" },
                                "limit": { "type": "integer" },
                                "reason": { "type": "string" },
                                "title_contains": { "type": "string" },
                                "text_contains": { "type": "string" },
                                "ms": { "type": "integer" },
                                "timeout_ms": { "type": "integer" },
                                "optional": { "type": "boolean" }
                            },
                            "required": ["op"]
                        }
                    }
                },
                "required": ["steps"]
            }
        }),
        json!({
            "name": "extract",
            "description": "Read structured data with zero screenshots: browser `mode` `tables`/`fields`/`links`/`text`/`batch` (pass `urls` for batch up to 8 URLs, per-page format via `extract_mode` default `text`, auto temp session if none open), or `source` `desktop`/`clipboard`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "enum": ["browser", "desktop", "clipboard"], "default": "browser" },
                    "session_id": { "type": "string", "default": "default" },
                    "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                    "mode": { "type": "string", "enum": ["tables", "fields", "links", "text", "batch"], "default": "tables" },
                    "extract_mode": { "type": "string", "enum": ["tables", "fields", "links", "text"] },
                    "urls": { "type": "array", "maxItems": 8, "items": { "type": "string" } },
                    "selectors": { "type": "object", "additionalProperties": { "type": "string" } },
                    "limit": { "type": "integer", "default": 20 }
                }
            }
        }),
        json!({
            "name": "browser",
            "description": "Manage persistent 4-mode CDP browser sessions (`open`, `navigate`, `state`, `click`, `type`, `fill_form`, `extract`, `batch_extract`, `console`, `network`, `close`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["open", "navigate", "state", "click", "type", "fill_form", "extract", "batch_extract", "console", "network", "close"] },
                    "session_id": { "type": "string", "default": "default" },
                    "transport": { "type": "string", "enum": ["ephemeral", "persistent", "cdp_attach", "steel_api"] },
                    "headed": { "type": "boolean", "default": false },
                    "url": { "type": "string" },
                    "start_url": { "type": "string" },
                    "profile_dir": { "type": "string" },
                    "cdp_url": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "root_ref": { "type": "string" },
                    "query": { "type": "string" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "secret_env": { "type": "string" },
                    "fields": { "type": "array" },
                    "mode": { "type": "string" },
                    "urls": { "type": "array", "items": { "type": "string" } },
                    "include_screenshot": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "default": 50 }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "skill",
            "description": "Skills, recorder, discovery (`discover`/`invoke`), plus `list`/`inspect`/`compile`/`run`/`delete`/`record_*`/`retro`/`prune`/`update`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["discover", "invoke", "list", "inspect", "compile", "run", "delete", "record_start", "record_stop", "record_status", "retro", "prune", "update"] },
                    "query": { "type": "string" },
                    "tool": { "type": "string" },
                    "args": { "type": "object" },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "run_dir": { "type": "string" },
                    "steps": { "type": "array" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" } },
                    "auto_parameterize": { "type": "boolean", "default": true },
                    "vars": { "type": "object", "additionalProperties": { "type": "string" } },
                    "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                    "session_id": { "type": "string" },
                    "limit": { "type": "integer" },
                    "max_age_days": { "type": "integer" },
                    "dry_run": { "type": "boolean", "default": false },
                    "yes": { "type": "boolean", "default": false },
                    "allow_high": { "type": "boolean", "default": false }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "human",
            "description": "Control switch, cursor, HITL resume & dialog rules (`status`/`acquire`/`release`/`toggle`/`configure`/`self_test`/`resume`/`resume_chain`/`resume_task`/`annotate`/`dialog_rules`). `status` reports `operator_hold` (human physical-hotkey lock that AI cannot release via `acquire`/`toggle` — do not retry), real hotkey registration conflicts, hook health, `hook_liveness` and `lease_health` (human-lock owner PID/heartbeat; stale owners are reported, never auto-cleared) (`recommended_control_switch` + `recommended_control_switch_channel` tell which key and channel actually work; auto fallbacks Ctrl+Alt+P/K/F9 when Ctrl+Alt+M is occupied, plus CUA_HUB_CONTROL_HOTKEY=Ctrl+Alt+<A-Z|F1-F12>); `self_test` runs a safe end-to-end SendInput takeover self-test from clean AI state and restores AI ownership.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "acquire", "release", "toggle", "configure", "self_test", "resume", "resume_chain", "resume_task", "annotate", "dialog_rules"], "default": "status" },
                    "policy": { "type": "string", "enum": ["manual", "auto_yield", "unrestricted"] },
                    "motion": { "type": "string", "enum": ["smooth", "instant"] },
                    "visual_mode": { "type": "string", "enum": ["ambient", "cursor_only", "border_only", "off", "cycle"] },
                    "visual_cursor": { "type": "boolean" },
                    "auto_resume_ms": { "type": "integer" },
                    "auto_release_after_action": { "type": "boolean" },
                    "show_bar": { "type": "boolean" },
                    "resume_token": { "type": "string" },
                    "run_id": { "type": "string" },
                    "op": { "type": "string", "enum": ["list", "add", "remove", "clear_session"] },
                    "rule": { "type": "object" },
                    "kind": { "type": "string" },
                    "items": { "type": "array" },
                    "clear": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "app_fast",
            "description": "Fast non-visual OS operations: `list_windows`, `list_apps`, `launch_app`, `focus_window`, `clipboard_get`, `clipboard_set`, `screen_info`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list_windows", "list_apps", "launch_app", "focus_window", "clipboard_get", "clipboard_set", "screen_info"] },
                    "filter": { "type": "string" },
                    "query": { "type": "string" },
                    "include_minimized": { "type": "boolean" },
                    "include_all": { "type": "boolean" },
                    "app": { "type": "string" },
                    "timeout_ms": { "type": "integer" },
                    "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                    "text": { "type": "string" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "raw",
            "description": "Low-level precision escape hatch for canvas/custom widgets (`click`, `type_text`, `key`, `move`, `drag`, `scroll`, `mouse_down`, `mouse_up`, `key_down`, `key_up`, `capture_screen`, `capture_window`, `secondary_action`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["click", "type_text", "key", "move", "drag", "scroll", "mouse_down", "mouse_up", "key_down", "key_up", "capture_screen", "capture_window", "secondary_action"] },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "x2": { "type": "integer" },
                    "y2": { "type": "integer" },
                    "dx": { "type": "integer" },
                    "dy": { "type": "integer" },
                    "right": { "type": "boolean" },
                    "double": { "type": "boolean" },
                    "button": { "type": "string" },
                    "text": { "type": "string" },
                    "combo": { "type": "string" },
                    "window": { "oneOf": [{ "type": "string" }, { "type": "integer", "minimum": 1 }] },
                    "observation_id": { "type": "string" },
                    "element_index": { "type": "integer" },
                    "secondary_action": { "type": "string" }
                },
                "required": ["action"]
            }
        }),
    ]
}

pub async fn handle_super_tool(name: &str, args: &Value) -> Option<Value> {
    match name {
        "sense" => Some(handle_sense(args).await),
        "run_flow" => Some(flow::run_flow(args).await),
        "extract" => Some(handle_extract(args).await),
        "browser" => Some(handle_browser(args).await),
        "skill" => Some(handle_skill(args).await),
        "human" => Some(handle_human(args).await),
        "app_fast" => Some(handle_app_fast(args).await),
        "raw" => Some(handle_raw(args).await),
        _ => None,
    }
}

/// Infer `sense` target from explicit `target`, window/app selector, or browser
/// session. Passing `app` must never silently fall through to `"desktop"` (which
/// has no UIA tree and returns an empty window).
fn sense_target_for(args: &Value) -> String {
    if let Some(t) = args["target"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return t.to_ascii_lowercase();
    }
    if args.get("window").is_some_and(|v| !v.is_null())
        || args
            .get("app")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    {
        "window".to_string()
    } else if args.get("session_id").is_some_and(|v| !v.is_null()) {
        "browser".to_string()
    } else {
        "desktop".to_string()
    }
}

/// Normalize common caller aliases (`app` -> `window`, `max_depth` -> `depth`,
/// `baseline_reset` -> `reset_baseline`) and collect unknown parameter names so
/// typos are surfaced via `warnings` instead of silently ignored.
fn sense_param_plan(args: &Value) -> (Value, Vec<String>) {
    let allowed: std::collections::BTreeSet<&str> = [
        "target",
        "window",
        "app",
        "session_id",
        "include_screenshot",
        "include_related",
        "interactive_only",
        "container",
        "filter",
        "root_ref",
        "query",
        "include_minimized",
        "disable_diffing",
        "max_nodes",
        "depth",
        "max_depth",
        "baseline_reset",
        "reset_baseline",
        "include_text",
        "mode",
        "limit",
        "selector",
        "urls",
        "max_edge",
        "quality",
        "region",
        "fps",
    ]
    .into_iter()
    .collect();

    let mut out = json!({});
    let mut unknown: Vec<String> = Vec::new();
    if let Some(obj) = args.as_object() {
        for (k, v) in obj {
            if allowed.contains(k.as_str()) {
                out[k] = v.clone();
            } else {
                unknown.push(k.clone());
            }
        }
    }
    unknown.sort();

    if out.get("window").is_none() || out["window"].is_null() {
        if let Some(app) = out.get("app").and_then(Value::as_str) {
            if !app.trim().is_empty() {
                out["window"] = json!(app.trim());
            }
        }
    }
    // `window_state` resolves `window` (string/int); strip `app` so forwarded args
    // don't carry redundant selectors.
    if let Some(m) = out.as_object_mut() {
        m.remove("app");
        m.remove("max_depth");
        m.remove("baseline_reset");
    }
    if let Some(d) = args.get("max_depth").and_then(Value::as_u64) {
        if args.get("depth").is_none() {
            out["depth"] = json!(d);
        }
    }
    if let Some(b) = args.get("baseline_reset").and_then(Value::as_bool) {
        if args.get("reset_baseline").is_none() {
            out["reset_baseline"] = json!(b);
        }
    }
    (out, unknown)
}

fn attach_sense_warnings(mut res: Value, unknown: &[String]) -> Value {
    if unknown.is_empty() {
        return res;
    }
    let warnings: Vec<String> = vec![format!(
        "unknown sense parameter(s) ignored: {}. Valid parameters: target, window, app, session_id, include_screenshot, include_related, interactive_only, container, filter, root_ref, query, include_minimized, disable_diffing, max_nodes, depth (alias max_depth).",
        unknown.join(", ")
    )];
    if let Some(text) = res["content"][0]["text"].as_str().map(str::to_string) {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&text) {
            if parsed.is_object() {
                parsed["warnings"] = json!(warnings);
                res["content"][0]["text"] = json!(parsed.to_string());
            }
        }
    }
    res
}

async fn handle_sense(args: &Value) -> Value {
    let target = sense_target_for(args);
    let (normalized, unknown) = sense_param_plan(args);

    let res = match target.as_str() {
        "desktop" => {
            let mut win_args = json!({});
            if let Some(q) = args["query"].as_str().or_else(|| args["filter"].as_str()) {
                win_args["query"] = json!(q);
            }
            if let Some(m) = args["include_minimized"].as_bool() {
                win_args["include_minimized"] = json!(m);
            }
            let wins = call_tool_single_inner("list_windows", &win_args).await;
            let screen = call_tool_single_inner("screen_info", &json!({})).await;
            tool_ok(json!({
                "ok": !wins["isError"].as_bool().unwrap_or(false),
                "target": "desktop",
                "screen": serde_json::from_str::<Value>(
                    screen["content"][0]["text"].as_str().unwrap_or("{}")
                ).unwrap_or(Value::Null),
                "windows": serde_json::from_str::<Value>(
                    wins["content"][0]["text"].as_str().unwrap_or("[]")
                ).unwrap_or(Value::Null),
            }))
        }
        "window" => {
            let mut forwarded = normalized.clone();
            if let Some(map) = forwarded.as_object_mut() {
                map.entry("include_screenshot").or_insert(json!(false));
                map.entry("include_text").or_insert(json!(true));
                map.entry("interactive_only").or_insert(json!(true));
            }
            let mut res = call_tool_single_inner("window_state", &forwarded).await;
            if !res["isError"].as_bool().unwrap_or(false) {
                if let Some(text) = res["content"][0]["text"].as_str() {
                    if let Ok(mut parsed) = serde_json::from_str::<Value>(text) {
                        let app_hint = parsed["window"]["app"]
                            .as_str()
                            .or_else(|| parsed["window"]["title"].as_str())
                            .unwrap_or("");
                        let matched = crate::skill_compiler::find_matching_skills_for_app(app_hint);
                        if !matched.is_empty() {
                            parsed["matched_skills"] = json!(matched);
                            res["content"][0]["text"] = json!(parsed.to_string());
                        }
                    }
                }
            }
            res
        }
        "browser" => {
            let mut forwarded = normalized.clone();
            if let Some(map) = forwarded.as_object_mut() {
                map.entry("include_screenshot").or_insert(json!(false));
            }
            call_tool_single_inner("browser_state", &forwarded).await
        }
        "screen" => call_tool_single_inner("capture_screen", &normalized).await,
        other => tool_err(format!(
            "unknown sense target `{other}` (expected desktop, window, browser, or screen)"
        )),
    };

    attach_sense_warnings(res, &unknown)
}

async fn handle_extract(args: &Value) -> Value {
    let source = args["source"]
        .as_str()
        .unwrap_or_else(|| {
            if args.get("window").is_some() {
                "desktop"
            } else {
                "browser"
            }
        })
        .trim()
        .to_ascii_lowercase();

    match source.as_str() {
        "clipboard" => call_tool_single_inner("clipboard_get", &json!({})).await,
        "desktop" => {
            let mut forwarded = args.clone();
            if let Some(map) = forwarded.as_object_mut() {
                map.insert("include_screenshot".into(), json!(false));
                map.insert("include_text".into(), json!(true));
                map.entry("disable_diffing").or_insert(json!(true));
            }
            call_tool_single_inner("window_state", &forwarded).await
        }
        "browser" => {
            if args["mode"].as_str() == Some("batch") || args.get("urls").is_some() {
                call_tool_single_inner("browser_batch_extract", args).await
            } else {
                call_tool_single_inner("browser_extract", args).await
            }
        }
        other => tool_err(format!(
            "unknown extract source `{other}` (expected browser, desktop, or clipboard)"
        )),
    }
}

async fn handle_browser(args: &Value) -> Value {
    let Some(action) = args["action"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
    else {
        return tool_err("`browser` requires `action`");
    };
    let target_tool = match action.as_str() {
        "open" => "browser_open",
        "navigate" => "browser_navigate",
        "state" => "browser_state",
        "click" => "browser_click",
        "type" => "browser_type",
        "fill_form" => "browser_fill_form",
        "extract" => "browser_extract",
        "batch_extract" => "browser_batch_extract",
        "console" => "browser_console",
        "network" => "browser_network",
        "close" => "browser_close",
        other => return tool_err(format!("unknown browser action `{other}`")),
    };
    call_tool_single_inner(target_tool, args).await
}

async fn handle_skill(args: &Value) -> Value {
    let Some(action) = args["action"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
    else {
        return tool_err(
            "`skill` requires `action` (`list`, `inspect`, `compile`, `run`, `delete`, `record_start`, `record_stop`, `record_status`)",
        );
    };
    let dir = skill_compiler::skills_dir();

    match action.as_str() {
        "discover" => {
            // 动态发现：平时只暴露 8 个超级工具省上下文，需要细粒度能力时
            // 按关键词搜全部工具目录，命中才返回完整 schema。
            let query = args["query"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 60) as usize;
            let defs = super::protocol::tool_defs();
            let mut hits = Vec::new();
            if let Some(items) = defs.as_array() {
                for item in items {
                    let name = item["name"].as_str().unwrap_or("");
                    if SUPER_TOOL_NAMES.contains(&name) { continue; }
                    let desc = item["description"].as_str().unwrap_or("");
                    if query.is_empty() {
                        hits.push(json!({"name": name, "description": desc}));
                    } else if name.to_ascii_lowercase().contains(&query)
                        || desc.to_ascii_lowercase().contains(&query) {
                        hits.push(json!({"name": name, "description": desc, "inputSchema": item["inputSchema"]}));
                    }
                    if hits.len() >= limit { break; }
                }
            }
            tool_ok(json!({"ok": true, "action": "discover", "query": query, "count": hits.len(), "tools": hits,
                "hint": "Call skill(action=\"invoke\", tool=\"<name>\", args={...}) to run one."}))
        }
        "invoke" => {
            let Some(tool) = args["tool"].as_str().filter(|s| !s.trim().is_empty()) else {
                return tool_err("`skill invoke` requires `tool` (find names via action=\"discover\")");
            };
            if SUPER_TOOL_NAMES.contains(&tool) {
                return tool_err("invoke only calls atomic tools; call super tools directly");
            }
            let known = super::protocol::tool_defs().as_array()
                .is_some_and(|items| items.iter().any(|i| i["name"].as_str() == Some(tool)));
            if !known {
                return tool_err(format!("unknown tool `{tool}`; search via skill(action=\"discover\", query=\"...\")"));
            }
            let tool_args = if args["args"].is_object() { args["args"].clone() } else { json!({}) };
            call_tool_single_inner(tool, &tool_args).await
        }
        "record_start" => {
            crate::demo_recorder::ensure_resolver_registered();
            let name = args["name"].as_str();
            match cua_io::supervise::start_recording(name) {
                Ok(status) => tool_ok(json!({
                    "ok": true,
                    "action": "record_start",
                    "status": status,
                    "hotkey": "Ctrl+Alt+R",
                    "note": "Desktop control handed to Human. Perform your demonstration, then press Ctrl+Alt+R, click [■ 停止] on the bar, or call skill(action=\"record_stop\", name=\"...\")."
                })),
                Err(e) => tool_err(e),
            }
        }
        "record_status" => {
            crate::demo_recorder::ensure_resolver_registered();
            let status = cua_io::recorder::recorder_status();
            tool_ok(json!({
                "ok": true,
                "action": "record_status",
                "status": status,
            }))
        }
        "record_stop" => {
            crate::demo_recorder::ensure_resolver_registered();
            let session = if cua_io::recorder::is_recording() {
                match cua_io::supervise::stop_recording() {
                    Ok(s) => s,
                    Err(e) => return tool_err(e),
                }
            } else if let Some(s) = cua_io::recorder::take_last_session() {
                s
            } else {
                return tool_err("not_recording: no active or recently stopped demonstration session found");
            };

            let bindings: Vec<(String, String)> = args["params"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let auto_param = args["auto_parameterize"].as_bool().unwrap_or(true);
            let skill_name = args["name"]
                .as_str()
                .map(str::to_string)
                .or_else(|| session.name.clone());
            let desc = args["description"].as_str().unwrap_or("");

            match crate::demo_recorder::compile_recorded_session(
                &session,
                skill_name.as_deref(),
                desc,
                &bindings,
                auto_param,
            ) {
                Ok(report) => tool_ok(json!({
                    "ok": true,
                    "action": "record_stop",
                    "report": report,
                })),
                Err(e) => tool_err(e),
            }
        }
        "list" => match skill_compiler::list_skills(&dir) {
            Ok(names) => {
                let mut items = Vec::with_capacity(names.len());
                for name in names {
                    if let Ok(sk) = skill_compiler::load_skill(&dir, &name) {
                        items.push(json!({
                            "name": sk.name,
                            "version": sk.version,
                            "description": sk.description,
                            "params": sk.params,
                            "defaults": sk.defaults,
                            "kind": if !sk.flow_steps.is_empty() { "flow" } else { "trajectory" },
                            "steps": if !sk.flow_steps.is_empty() { sk.flow_steps.len() } else { sk.steps.len() },
                            "created_at": sk.created_at,
                        }));
                    }
                }
                tool_ok(json!({
                    "ok": true,
                    "dir": dir.display().to_string(),
                    "count": items.len(),
                    "skills": items,
                }))
            }
            Err(e) => tool_err(e),
        },
        "inspect" => {
            let Some(name) = args["name"].as_str() else {
                return tool_err("`skill(inspect)` requires `name`");
            };
            match skill_compiler::load_skill(&dir, name) {
                Ok(sk) => tool_ok(json!({ "ok": true, "skill": sk })),
                Err(e) => tool_err(e),
            }
        }
        "delete" => {
            let Some(name) = args["name"].as_str() else {
                return tool_err("`skill(delete)` requires `name`");
            };
            match skill_compiler::delete_skill(&dir, name) {
                Ok(deleted) => tool_ok(json!({ "ok": true, "name": name, "deleted": deleted })),
                Err(e) => tool_err(e),
            }
        }
        "compile" => {
            let Some(name) = args["name"].as_str() else {
                return tool_err("`skill(compile)` requires `name`");
            };
            let bindings: Vec<(String, String)> = args["params"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            let compiled = if let Some(steps) = args["steps"].as_array() {
                let desc = args["description"].as_str().unwrap_or("");
                skill_compiler::compile_from_flow_steps(name, desc, steps, &bindings)
            } else if let Some(run_dir) = args["run_dir"].as_str() {
                skill_compiler::compile_from_steps_jsonl(name, &PathBuf::from(run_dir), &bindings)
            } else {
                return tool_err(
                    "`skill(compile)` requires either `steps` (flow array) or `run_dir`",
                );
            };

            match compiled {
                Ok(sk) => match skill_compiler::save_skill(&dir, &sk) {
                    Ok(path) => tool_ok(json!({
                        "ok": true,
                        "name": sk.name,
                        "path": path.display().to_string(),
                        "params": sk.params,
                        "steps": if !sk.flow_steps.is_empty() { sk.flow_steps.len() } else { sk.steps.len() },
                        "kind": if !sk.flow_steps.is_empty() { "flow" } else { "trajectory" },
                    })),
                    Err(e) => tool_err(e),
                },
                Err(e) => tool_err(e),
            }
        }
        "run" => {
            let Some(name) = args["name"].as_str() else {
                return tool_err("`skill(run)` requires `name`");
            };
            let vars: HashMap<String, String> = args["vars"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            v.as_str()
                                .map(|s| (k.clone(), s.to_string()))
                                .or_else(|| Some((k.clone(), v.to_string())))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let dry_run = args["dry_run"].as_bool().unwrap_or(false);
            let skill = match skill_compiler::load_skill(&dir, name) {
                Ok(s) => s,
                Err(e) => return tool_err(e),
            };
            if !skill.flow_steps.is_empty() {
                let rendered = match skill_compiler::render_skill_flow_steps(&skill, &vars) {
                    Ok(steps) => steps,
                    Err(e) => return tool_err(e),
                };
                if dry_run {
                    return tool_ok(json!({
                        "ok": true,
                        "dry_run": true,
                        "skill": skill.name,
                        "steps": rendered,
                    }));
                }
                let mut flow_args = json!({
                    "steps": rendered,
                    "background_preferred": args["background_preferred"].as_bool().unwrap_or(true),
                });
                if let Some(w) = args.get("window").filter(|v| !v.is_null()) {
                    flow_args["window"] = w.clone();
                }
                if let Some(sid) = args["session_id"].as_str() {
                    flow_args["session_id"] = json!(sid);
                }
                return flow::run_flow(&flow_args).await;
            }
            let yes = args["yes"].as_bool().unwrap_or_else(super::protocol::default_yes_flag);
            let allow_high = args["allow_high"].as_bool().unwrap_or_else(super::protocol::default_allow_high_flag);
            match skill_compiler::run_compiled_skill(name, &vars, dry_run, yes, allow_high).await {
                Ok(()) => tool_ok(json!({
                    "ok": true,
                    "skill": skill.name,
                    "dry_run": dry_run,
                    "steps": skill.steps.len(),
                    "llm_tokens": 0,
                })),
                Err(e) => tool_err(e),
            }
        }
        "retro" => {
            let limit = args["limit"].as_u64().unwrap_or(30).clamp(1, 500) as usize;
            match with_admin_state_db(|db| db.retro_report(limit).map_err(|e| e.to_string())) {
                Ok(report) => tool_ok(json!({
                    "ok": true,
                    "action": "retro",
                    "llm_tokens": 0,
                    "report": report,
                })),
                Err(e) => tool_err(e),
            }
        }
        "prune" => {
            let max_age_days = args["max_age_days"].as_u64().unwrap_or(30).clamp(1, 3650) as u32;
            let max_cache = args["max_cache_entries"].as_u64().unwrap_or(2000) as usize;
            let max_runs = args["max_runs"].as_u64().unwrap_or(500) as usize;
            match with_admin_state_db(|db| {
                db.prune_stale(max_age_days, max_cache, max_runs)
                    .map_err(|e| e.to_string())
            }) {
                Ok(pruned) => tool_ok(json!({
                    "ok": true,
                    "action": "prune",
                    "max_age_days": max_age_days,
                    "max_cache_entries": max_cache,
                    "max_runs": max_runs,
                    "pruned": pruned,
                })),
                Err(e) => tool_err(e),
            }
        }
        "update" => {
            let check_only = args["dry_run"].as_bool().unwrap_or(false);
            match crate::updater::run_update_structured(check_only, None, false).await {
                Ok(outcome) => tool_ok(json!({
                    "ok": true,
                    "action": "update",
                    "check_only": check_only,
                    "outcome": outcome,
                })),
                Err(e) => tool_err(format!("update failed: {e}")),
            }
        }
        other => tool_err(format!(
            "unknown skill action `{other}` (expected discover, invoke, list, inspect, compile, run, delete, record_start, record_stop, record_status, retro, prune, or update)"
        )),
    }
}

fn with_admin_state_db<T>(
    f: impl FnOnce(&cua_core::state::StateDb) -> Result<T, String>,
) -> Result<T, String> {
    let path = cua_core::state::default_db_path();
    if let Some(global) = cua_core::state::global_db() {
        if global.path() == path {
            return f(global).map_err(|e| format!("state db query failed: {e}"));
        }
    }
    let db = cua_core::state::open_at(&path)
        .map_err(|e| format!("state db unavailable at {}: {e}", path.display()))?;
    f(&db).map_err(|e| format!("state db query failed: {e}"))
}

async fn handle_human(args: &Value) -> Value {
    let action = args["action"]
        .as_str()
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "resume" => {
            let has_token = args["resume_token"]
                .as_str()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let has_run_id = args["run_id"]
                .as_str()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if has_token {
                if let Some(tok) = args["resume_token"].as_str() {
                    if flow::has_paused_flow(tok) {
                        return flow::resume_flow(args).await;
                    }
                }
                super::chain::call_tool("resume_chain", args).await
            } else if has_run_id {
                call_tool_single_inner("resume_task", args).await
            } else {
                tool_err(
                    "`human` action `resume` requires `resume_token` (paused flow/chain) or `run_id` (paused task run)",
                )
            }
        }
        "resume_chain" => {
            if let Some(tok) = args["resume_token"].as_str() {
                if flow::has_paused_flow(tok) {
                    return flow::resume_flow(args).await;
                }
            }
            super::chain::call_tool("resume_chain", args).await
        }
        "resume_task" => call_tool_single_inner("resume_task", args).await,
        "annotate" => flow::execute_annotate(args).await,
        "dialog_rules" => super::dialog_guard::handle_dialog_rules_tool(args),
        _ => call_tool_single_inner("pointer_control", args).await,
    }
}

async fn handle_app_fast(args: &Value) -> Value {
    let Some(action) = args["action"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
    else {
        return tool_err("`app_fast` requires `action`");
    };
    let tool = match action.as_str() {
        "list_windows" => "list_windows",
        "list_apps" => "list_apps",
        "launch_app" => "launch_app",
        "focus_window" => "focus_window",
        "clipboard_get" => "clipboard_get",
        "clipboard_set" => "clipboard_set",
        "screen_info" => "screen_info",
        other => return tool_err(format!("unknown app_fast action `{other}`")),
    };
    let mut forwarded = args.clone();
    if tool == "list_windows" && forwarded.get("query").is_none() {
        if let Some(f) = forwarded.get("filter").cloned() {
            if let Some(map) = forwarded.as_object_mut() {
                map.insert("query".into(), f);
            }
        }
    }
    call_tool_single_inner(tool, &forwarded).await
}

async fn handle_raw(args: &Value) -> Value {
    let Some(action) = args["action"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
    else {
        return tool_err("`raw` requires `action`");
    };
    if action == "secondary_action" {
        let mut forwarded = args.clone();
        if let Some(sa) = args["secondary_action"].as_str() {
            forwarded["action"] = json!(sa);
        }
        return call_tool_single_inner("perform_secondary_action", &forwarded).await;
    }
    let tool = match action.as_str() {
        "click" => "click",
        "type_text" => "type_text",
        "key" => "key",
        "move" => "move",
        "drag" => "drag",
        "scroll" => "scroll",
        "mouse_down" => "mouse_down",
        "mouse_up" => "mouse_up",
        "key_down" => "key_down",
        "key_up" => "key_up",
        "capture_screen" => "capture_screen",
        "capture_window" => "capture_window",
        other => return tool_err(format!("unknown raw action `{other}`")),
    };
    call_tool_single_inner(tool, args).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn super_profile_exposes_exactly_eight_compact_tools() {
        let defs = super_tool_defs();
        assert_eq!(defs.len(), 8);
        let names: Vec<&str> = defs.iter().filter_map(|d| d["name"].as_str()).collect();
        assert_eq!(names, SUPER_TOOL_NAMES);
        let serialized = serde_json::to_string(&defs).unwrap();
        // Keep super compact schema within the AGENTS.md 9,000-char budget
        // (~8.1k chars after schema alignment, ~2.1k tokens).
        assert!(
            serialized.len() <= 9_000,
            "super schema too large: {} bytes",
            serialized.len()
        );
    }

    #[test]
    fn sense_accepts_app_and_flags_unknown_params_instead_of_silently_returning_desktop() {
        let defs = super_tool_defs();
        let sense = defs.iter().find(|d| d["name"] == "sense").unwrap();
        assert!(sense["inputSchema"]["properties"]["app"].is_object());

        // `app` alone must infer target `window`, map to `window` selector, and
        // route `max_depth` -> `depth` cleanly without unknown warnings.
        let args = json!({"app": "Notepad", "max_depth": 5, "include_screenshot": false});
        assert_eq!(sense_target_for(&args), "window");
        let (norm, unknown) = sense_param_plan(&args);
        assert!(unknown.is_empty(), "unexpected unknowns: {unknown:?}");
        assert_eq!(norm["window"], json!("Notepad"));
        assert_eq!(norm["depth"], json!(5));
        assert!(norm.get("app").is_none());
        assert!(norm.get("max_depth").is_none());

        // `window` explicit selector still works and unknown typos are reported.
        let typo_args = json!({"window": "Edge", "max_dept": 3, "unknown_knob": true});
        assert_eq!(sense_target_for(&typo_args), "window");
        let (norm2, unknown2) = sense_param_plan(&typo_args);
        assert_eq!(
            unknown2,
            vec!["max_dept".to_string(), "unknown_knob".to_string()]
        );
        assert!(norm2.get("max_dept").is_none());
        let decorated =
            attach_sense_warnings(tool_ok(json!({"ok": true, "target": "window"})), &unknown2);
        let text = decorated["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["ok"], json!(true));
        assert!(parsed["warnings"][0]
            .as_str()
            .unwrap_or("")
            .contains("max_dept"));

        // Desktop fallback still preserved when neither window nor app is given.
        assert_eq!(sense_target_for(&json!({})), "desktop");
    }

    #[test]
    fn human_and_extract_schemas_match_implemented_handlers() {
        let defs = super_tool_defs();
        let human = defs.iter().find(|d| d["name"] == "human").unwrap();
        let actions: Vec<&str> = human["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for expected in [
            "resume",
            "resume_chain",
            "resume_task",
            "annotate",
            "dialog_rules",
        ] {
            assert!(actions.contains(&expected), "human enum missing {expected}");
        }

        let extract = defs.iter().find(|d| d["name"] == "extract").unwrap();
        let desc = extract["description"].as_str().unwrap_or("");
        assert!(
            !desc.contains("`controls`"),
            "extract desc must not advertise non-existent controls mode: {desc}"
        );
        assert!(extract["inputSchema"]["properties"]["extract_mode"].is_object());
    }

    #[tokio::test]
    async fn extract_batch_routes_and_validates_without_dispatching_batch_to_js() {
        // Empty `urls` fails cleanly on URL validation (not on `mode: "batch"` mode rejection).
        let empty = handle_extract(&json!({"mode": "batch", "urls": []})).await;
        assert_eq!(empty["isError"].as_bool(), Some(true));
        let msg = empty["content"][0]["text"].as_str().unwrap_or("");
        assert!(!msg.contains("unsupported extract mode `batch`"), "{msg}");
        assert!(msg.contains("non-empty `urls`"), "{msg}");

        // A bad per-page `extract_mode` is reported against `extract_mode`, not `batch`.
        let bad_inner = handle_extract(
            &json!({"mode": "batch", "extract_mode": "bogus_mode", "urls": ["https://a.example"]}),
        )
        .await;
        assert_eq!(bad_inner["isError"].as_bool(), Some(true));
        let bad_msg = bad_inner["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            bad_msg.contains("unsupported extract mode `bogus_mode`"),
            "{bad_msg}"
        );
    }

    #[tokio::test]
    async fn human_bare_resume_without_token_gives_actionable_error() {
        let res = handle_human(&json!({"action": "resume"})).await;
        assert_eq!(res["isError"].as_bool(), Some(true));
        let text = res["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("resume_token"), "unexpected message: {text}");
        assert!(
            !text.contains("unknown pointer_control"),
            "must not leak pointer_control error: {text}"
        );
    }

    #[tokio::test]
    async fn super_browser_open_url_alias_reaches_scheme_validation() {
        let res = handle_browser(&json!({"action": "open", "url": "javascript:alert(1)"})).await;
        assert_eq!(res["isError"].as_bool(), Some(true));
    }

    #[tokio::test]
    async fn skill_discover_searches_catalog_and_invoke_rejects_unknown() {
        let found = handle_skill(&json!({"action": "discover", "query": "clipboard"})).await;
        let text = found["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            text.contains("clipboard"),
            "discover should find clipboard tools: {text}"
        );
        let catalog = handle_skill(&json!({"action": "discover", "limit": 60})).await;
        let catalog_text = catalog["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            catalog_text.contains("\"count\":52"),
            "catalog should list 52 atomic tools: {catalog_text}"
        );
        let unknown = handle_skill(&json!({"action": "invoke", "tool": "no_such_tool_xyz"})).await;
        assert_eq!(unknown["isError"], true);
        let recursive = handle_skill(&json!({"action": "invoke", "tool": "skill"})).await;
        assert_eq!(recursive["isError"], true);
    }

    #[tokio::test]
    async fn mcp_skill_compile_list_inspect_dry_run_and_delete() {
        let _global_guard = super::super::chain::TEST_GLOBAL_LOCK.lock().await;
        // Hold the env lock for the entire test body; previously it was dropped right after
        // set_var, letting another test clear CUA_HUB_SKILLS_DIR mid-run and redirect writes
        // into the real `data/skills` directory.
        let _env_guard = crate::skill_compiler::TEST_SKILL_ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("cua_super_skill_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("CUA_HUB_SKILLS_DIR", &dir);

        let compiled = handle_skill(&json!({
            "action": "compile",
            "name": "demo_wait",
            "description": "Parameterized wait skill",
            "steps": [
                { "op": "wait_for", "ms": 2 },
                { "op": "pause_for_human", "reason": "Check {{env_name}}" }
            ]
        }))
        .await;
        assert_eq!(compiled["isError"], false);

        let listed = handle_skill(&json!({ "action": "list" })).await;
        assert_eq!(listed["isError"], false);
        assert!(listed["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("demo_wait"));

        let dry = handle_skill(&json!({
            "action": "run",
            "name": "demo_wait",
            "vars": { "env_name": "staging" },
            "dry_run": true
        }))
        .await;
        assert_eq!(dry["isError"], false);
        assert!(dry["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Check staging"));

        let deleted = handle_skill(&json!({ "action": "delete", "name": "demo_wait" })).await;
        assert_eq!(deleted["isError"], false);

        // Verify MCP skill(record_start -> record_status -> record_stop -> run dry_run) roundtrip!
        cua_io::recorder::reset_for_tests();
        let started = handle_skill(&json!({
            "action": "record_start",
            "name": "recorded_macro"
        }))
        .await;
        assert_eq!(started["isError"], false);

        cua_io::recorder::feed_enriched_event(cua_io::recorder::EnrichedInputEvent {
            raw: cua_io::recorder::RawInputEvent::KeyDown {
                vk: 0x41, // 'a'
                modifiers: cua_io::recorder::Modifiers::default(),
                ts_ms: 50,
            },
            target: Some(cua_io::recorder::RecordedTargetHint {
                app: "notepad".into(),
                control_type: "Edit".into(),
                name: "Query".into(),
                automation_id: "QueryInput".into(),
                ..Default::default()
            }),
        })
        .unwrap();

        let status = handle_skill(&json!({ "action": "record_status" })).await;
        assert_eq!(status["isError"], false);
        assert!(status["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"recording\":true"));

        let stopped = handle_skill(&json!({
            "action": "record_stop",
            "name": "recorded_macro"
        }))
        .await;
        assert_eq!(stopped["isError"], false);
        let stopped_txt = stopped["content"][0]["text"].as_str().unwrap();
        assert!(stopped_txt.contains("QueryInput"), "{stopped_txt}");

        let dry_rec = handle_skill(&json!({
            "action": "run",
            "name": "recorded_macro",
            "vars": { "query_input": "hello_world" },
            "dry_run": true
        }))
        .await;
        assert_eq!(dry_rec["isError"], false);
        assert!(dry_rec["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hello_world"));
        cua_io::recorder::reset_for_tests();
        cua_io::supervise::global_state().reset_running();

        std::env::remove_var("CUA_HUB_SKILLS_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_skill_retro_and_prune_zero_tokens() {
        let _global_guard = super::super::chain::TEST_GLOBAL_LOCK.lock().await;
        let db_path =
            std::env::temp_dir().join(format!("cua_super_retro_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        std::env::set_var("CUA_HUB_DB_PATH", &db_path);

        let db = cua_core::state::open_at(&db_path).expect("open temp db");
        let now = chrono::Utc::now().to_rfc3339();
        for i in 1..=2 {
            db.upsert_run(&cua_core::state::RunRow {
                run_id: format!("r{i}"),
                goal: "export daily csv".into(),
                status: "done".into(),
                entry_point: "mcp".into(),
                engine: "flow".into(),
                pause_reason: None,
                token_usage: 0,
                started_at: now.clone(),
                ended_at: Some(now.clone()),
                final_verdict: Some("done".into()),
                summary: None,
                step_count: 1,
            })
            .unwrap();
        }
        drop(db);

        let retro = handle_skill(&json!({ "action": "retro", "limit": 10 })).await;
        assert_eq!(retro["isError"], false);
        let retro_txt = retro["content"][0]["text"].as_str().unwrap();
        assert!(retro_txt.contains("\"llm_tokens\":0"), "{retro_txt}");
        assert!(retro_txt.contains("export daily csv"), "{retro_txt}");

        let pruned = handle_skill(&json!({
            "action": "prune",
            "max_age_days": 30,
            "max_runs": 1
        }))
        .await;
        assert_eq!(pruned["isError"], false);
        let pruned_txt = pruned["content"][0]["text"].as_str().unwrap();
        assert!(pruned_txt.contains("\"runs_deleted\":1"), "{pruned_txt}");

        std::env::remove_var("CUA_HUB_DB_PATH");
        let _ = std::fs::remove_file(&db_path);
    }

    #[tokio::test]
    async fn skill_update_action_is_exposed_and_never_panics() {
        let defs = super_tool_defs();
        let skill_def = defs.iter().find(|d| d["name"] == "skill").unwrap();
        let actions = skill_def["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(
            actions.iter().any(|v| v.as_str() == Some("update")),
            "skill enum must expose `update`"
        );
        // Verify unknown action error mentions `update` without touching the network.
        let bad = handle_skill(&json!({ "action": "bogus_xyz" })).await;
        assert_eq!(bad["isError"], true);
        assert!(bad["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("update"));
    }

    #[tokio::test]
    async fn human_dialog_rules_roundtrip_and_blocks_high_risk() {
        let _guard = crate::mcp::chain::TEST_GLOBAL_LOCK.lock().await;
        let tmp_dir =
            std::env::temp_dir().join(format!("cua-mcp-dialog-rules-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let rules_path = tmp_dir.join("dialog-rules.json");
        let _ = std::fs::remove_file(&rules_path);
        std::env::set_var("CUA_HUB_DIALOG_RULES_PATH", &rules_path);
        super::super::dialog_guard::reset_session_memory_for_tests();

        let added = handle_human(&json!({
            "action": "dialog_rules",
            "op": "add",
            "id": "eplan-page-tip",
            "app": "EPLAN.exe",
            "title_contains": "提示",
            "combo": "Return"
        }))
        .await;
        assert_eq!(added["isError"], false, "{added}");

        // High-risk rule must be refused cleanly.
        let blocked = handle_human(&json!({
            "action": "dialog_rules",
            "op": "add",
            "id": "bad-delete",
            "app": "EPLAN.exe",
            "title_contains": "删除确认",
            "combo": "Return"
        }))
        .await;
        assert_eq!(blocked["isError"], true, "{blocked}");

        let listed = handle_human(&json!({ "action": "dialog_rules", "op": "list" })).await;
        assert_eq!(listed["isError"], false, "{listed}");
        let list_txt = listed["content"][0]["text"].as_str().unwrap();
        assert!(list_txt.contains("eplan-page-tip"), "{list_txt}");

        let removed = handle_human(&json!({
            "action": "dialog_rules",
            "op": "remove",
            "id": "eplan-page-tip"
        }))
        .await;
        assert_eq!(removed["isError"], false, "{removed}");

        let cleared = handle_human(&json!({
            "action": "dialog_rules",
            "op": "clear_session"
        }))
        .await;
        assert_eq!(cleared["isError"], false, "{cleared}");

        std::env::remove_var("CUA_HUB_DIALOG_RULES_PATH");
        let _ = std::fs::remove_file(&rules_path);
    }
}
