//! Fine-grained persistent CDP browser session MCP tools (`browser_*`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};

use super::protocol::{tool_err, tool_ok};
use super::tools_desktop::required_str;

type SharedBrowser = Arc<tokio::sync::Mutex<cua_engine_browser::BrowserSession>>;
pub(super) static BROWSER_SESSIONS: OnceLock<Mutex<HashMap<String, SharedBrowser>>> =
    OnceLock::new();
pub(super) static NEXT_BROWSER_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn browser_sessions() -> &'static Mutex<HashMap<String, SharedBrowser>> {
    BROWSER_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn get_browser_session(session_id: &str) -> std::result::Result<SharedBrowser, Value> {
    browser_sessions()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session_id)
        .cloned()
        .ok_or_else(|| {
            tool_err(format!(
                "unknown browser session `{session_id}`; call `browser_open` first"
            ))
        })
}

/// Resolve plain `text` or an environment-variable secret (`secret_env`) for `browser_type`.
/// Returns `(actual_text, safe_log_label)` so secret values never leave Rust memory into logs/results.
pub(super) fn resolve_browser_type_payload(
    args: &Value,
) -> std::result::Result<(String, String), Value> {
    let secret_env = args["secret_env"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let plain_text = args["text"].as_str();
    match (secret_env, plain_text) {
        (Some(_), Some(_)) => Err(tool_err("pass either `text` or `secret_env`, not both")),
        (Some(var_name), None) => {
            let val = std::env::var(var_name).map_err(|_| {
                tool_err(format!(
                    "secret_env `{var_name}` is not set in the server environment"
                ))
            })?;
            if val.is_empty() {
                return Err(tool_err(format!(
                    "secret_env `{var_name}` is set but empty"
                )));
            }
            Ok((val, format!("<secret:env:{var_name}>")))
        }
        (None, Some(t)) => Ok((t.to_string(), format!("{} chars", t.chars().count()))),
        (None, None) => Err(tool_err(
            "`browser_type` requires either `text` or `secret_env`",
        )),
    }
}

/// Scrub raw secret values and readback snippets from errors when `secret_env` was used.
pub(super) fn redact_secret_error(err: &str, secret: &str, safe_label: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("neither an input")
        || lower.contains("not_found")
        || lower.contains("could not be resolved")
        || lower.contains("could not scroll")
        || lower.contains("could not put the caret")
    {
        if secret.is_empty() {
            return err.to_string();
        }
        return err.replace(secret, safe_label);
    }
    format!(
        "FAILED: typing {safe_label} failed or did not verify (readback details redacted for secret_env)"
    )
}

/// Resolve the initial page URL for `browser_open`: prefer `start_url` (core
/// schema name), fall back to `url` (common caller habit for `browser open`).
/// Whitespace-only values are ignored.
fn browser_open_start_url(args: &Value) -> Option<&str> {
    ["start_url", "url"]
        .into_iter()
        .filter_map(|key| args[key].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
}

/// Whether a `browser_*` MCP tool mutates browser/page state (opens, closes, or
/// navigates pages, creates/switches tabs in batch extract, clicks or types) and
/// must therefore pass the same human-control gate as physical input.
/// Pure read tools (`state`, `extract`, `console`, `network`) stay allowed under
/// `manual_hold`, matching `sense`.
pub(crate) fn browser_tool_mutates_state(name: &str) -> bool {
    matches!(
        name,
        "browser_open"
            | "browser_close"
            | "browser_navigate"
            | "browser_click"
            | "browser_type"
            | "browser_fill_form"
            | "browser_batch_extract"
    )
}

/// Run the human-control check for mutating browser tools via an injected `check_control`
/// closure so tests can exercise the gate decision without mutating global lease state.
fn enforce_browser_manual_gate(
    name: &str,
    check_control: impl FnOnce() -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    if browser_tool_mutates_state(name) {
        check_control().map_err(|e| {
            format!("{e}; browser action `{name}` is blocked while human holds control")
        })
    } else {
        Ok(())
    }
}

/// Check the human-control gate after pure argument/URL validation and right before
/// any session lookup, browser launch, or page mutation — mirroring physical input
/// injection, which checks `check_agent_control` at injection time (`input.rs`) rather
/// than at handler entry. Invalid arguments keep their specific validation errors.
fn gate_mutating_browser_action(name: &str) -> Option<Value> {
    enforce_browser_manual_gate(name, || {
        cua_io::supervise::check_agent_control().map_err(|e| e.to_string())
    })
    .err()
    .map(tool_err)
}

pub(super) async fn handle_browser_session_tool(name: &str, args: &Value) -> Value {
    let sid_arg = args["session_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match name {
        "browser_open" => {
            let allow_unsafe = args["allow_unsafe_schemes"].as_bool().unwrap_or(false);
            let start_url = browser_open_start_url(args);
            if let Some(url) = start_url {
                if let Err(e) = cua_engine_browser::validate_browser_url(url, allow_unsafe) {
                    return tool_err(e);
                }
            }
            let transport = match cua_engine_browser::BrowserTransport::from_options(
                args["transport"].as_str(),
                args["profile_dir"].as_str().map(PathBuf::from),
                args["cdp_url"].as_str().map(str::to_string),
                args["steel_api"].as_str().map(str::to_string),
                args["steel_api_key"].as_str().map(str::to_string),
            ) {
                Ok(t) => t,
                Err(e) => return tool_err(e),
            };
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let opts = cua_engine_browser::LaunchOptions {
                headed: args["headed"].as_bool().unwrap_or(false),
                start_url: start_url.map(str::to_string),
                window_size: (
                    args["width"].as_u64().unwrap_or(1440) as u32,
                    args["height"].as_u64().unwrap_or(900) as u32,
                ),
                transport,
                target_query: args["target_query"].as_str().map(str::to_string),
                allow_unsafe_schemes: allow_unsafe,
            };
            // `launch` performs the initial `start_url` navigation once, verifies it
            // (including `chrome-error` and unsafe redirect checks), and closes the
            // browser on failure. Do not navigate a second time here or swallow errors.
            let mut session = match cua_engine_browser::launch(opts).await {
                Ok(s) => s,
                Err(e) => return tool_err(format!("{e:#}")),
            };
            let loc = session.page_location().await.ok();
            let sid = sid_arg.map(str::to_string).unwrap_or_else(|| {
                format!(
                    "browser-{}",
                    NEXT_BROWSER_ID.fetch_add(1, Ordering::Relaxed)
                )
            });
            browser_sessions()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(sid.clone(), Arc::new(tokio::sync::Mutex::new(session)));
            tool_ok(json!({
                "ok": true,
                "session_id": sid,
                "url": loc.as_ref().map(|(u, _)| u.as_str()).unwrap_or(""),
                "title": loc.as_ref().map(|(_, t)| t.as_str()).unwrap_or(""),
            }))
        }
        "browser_close" => {
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let sid = sid_arg.unwrap_or("default");
            let removed = browser_sessions()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(sid);
            let Some(shared) = removed else {
                return tool_err(format!("no open browser session `{sid}`"));
            };
            let mut session = shared.lock().await;
            let _ = session.close().await;
            tool_ok(json!({ "ok": true, "closed": sid }))
        }
        "browser_navigate" => {
            let sid = sid_arg.unwrap_or("default");
            let url = match required_str(args, "url") {
                Ok(u) => u,
                Err(e) => return e,
            };
            let allow_unsafe = args["allow_unsafe_schemes"].as_bool().unwrap_or(false);
            if let Err(e) = cua_engine_browser::validate_browser_url(&url, allow_unsafe) {
                return tool_err(e);
            }
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            if let Err(e) = session.navigate(&url).await {
                return tool_err(e);
            }
            session.drain_events().await;
            let loc = session.page_location().await.ok();
            let mut payload = json!({
                "ok": true,
                "session_id": sid,
                "url": loc.as_ref().map(|(u, _)| u.as_str()).unwrap_or(&url),
                "title": loc.as_ref().map(|(_, t)| t.as_str()).unwrap_or(""),
            });
            attach_state_changes(&mut payload, &mut session);
            tool_ok(payload)
        }
        "browser_state" => {
            let sid = sid_arg.unwrap_or("default");
            let max_ax = args["max_ax"].as_u64().unwrap_or(100) as usize;
            let include_shot = args["include_screenshot"].as_bool().unwrap_or(false);
            let include_candidates = args["include_candidates"].as_bool().unwrap_or(false);
            let root_ref = args["root_ref"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let query = args["query"]
                .as_str()
                .or_else(|| args["filter"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            session.drain_events().await;
            let (url, title) = match session.page_location().await {
                Ok(v) => v,
                Err(e) => return tool_err(e),
            };
            let (candidates, ax_text) = session
                .ax_snapshot_scoped(max_ax, 8_000, root_ref, query)
                .await
                .unwrap_or_default();
            let spill =
                super::snapshot_spill::maybe_spill_snapshot(&format!("browser_{sid}"), &ax_text);
            let mut payload = json!({
                "session_id": sid,
                "url": url,
                "title": title,
                "ax_tree": spill.text,
            });
            if let Some(map) = payload.as_object_mut() {
                if spill.spilled {
                    map.insert("spilled".into(), json!(true));
                    map.insert(
                        "snapshot_path".into(),
                        json!(spill.path.as_ref().map(|p| p.display().to_string())),
                    );
                    map.insert("total_bytes".into(), json!(spill.total_bytes));
                    map.insert("omitted_lines".into(), json!(spill.omitted_lines));
                }
                if include_candidates {
                    map.insert("candidates".into(), json!(candidates));
                }
            }
            attach_state_changes(&mut payload, &mut session);
            let mut parts = vec![json!({
                "type": "text",
                "text": payload.to_string()
            })];
            if include_shot {
                if let Ok(bytes) = session.screenshot_jpeg(70).await {
                    use base64::Engine as _;
                    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                    parts.push(json!({ "type": "image", "data": b64, "mimeType": "image/jpeg" }));
                }
            }
            tool_ok(parts)
        }
        "browser_click" => {
            let sid = sid_arg.unwrap_or("default");
            let ref_id = args["ref_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let selector = args["selector"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if ref_id.is_none() && selector.is_none() {
                return tool_err("`browser_click` requires `ref_id` or `selector`");
            }
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            let res = match ref_id {
                Some(r) => session.click_ref(r).await,
                None => session.click(selector.unwrap_or_default()).await,
            };
            session.drain_events().await;
            match res {
                Ok(note) => {
                    let mut payload = json!({ "ok": true, "note": note });
                    attach_state_changes(&mut payload, &mut session);
                    tool_ok(payload)
                }
                Err(e) => tool_err(e),
            }
        }
        "browser_type" => {
            let sid = sid_arg.unwrap_or("default");
            let ref_id = args["ref_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let selector = args["selector"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if ref_id.is_none() && selector.is_none() {
                return tool_err("`browser_type` requires `ref_id` or `selector`");
            }
            let (payload, safe_label) = match resolve_browser_type_payload(args) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let is_secret = args["secret_env"]
                .as_str()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            let res = match ref_id {
                Some(r) => session.type_ref(r, &payload).await,
                None => {
                    session
                        .type_text(selector.unwrap_or_default(), &payload)
                        .await
                }
            };
            session.drain_events().await;
            match res {
                Ok(note) => {
                    let display = if is_secret {
                        format!("typed {safe_label}")
                    } else {
                        note
                    };
                    let mut out = json!({ "ok": true, "note": display });
                    attach_state_changes(&mut out, &mut session);
                    tool_ok(out)
                }
                Err(e) => {
                    if is_secret {
                        tool_err(redact_secret_error(&e.to_string(), &payload, &safe_label))
                    } else {
                        tool_err(e)
                    }
                }
            }
        }
        "browser_console" => {
            let sid = sid_arg.unwrap_or("default");
            let limit = args["limit"].as_u64().unwrap_or(50) as usize;
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            session.drain_events().await;
            let entries = session.console_logs(limit);
            tool_ok(json!({ "ok": true, "count": entries.len(), "entries": entries }))
        }
        "browser_network" => {
            let sid = sid_arg.unwrap_or("default");
            let limit = args["limit"].as_u64().unwrap_or(50) as usize;
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            session.drain_events().await;
            let entries = session.network_logs(limit);
            tool_ok(json!({ "ok": true, "count": entries.len(), "entries": entries }))
        }
        "browser_fill_form" => {
            let sid = sid_arg.unwrap_or("default");
            let Some(arr) = args["fields"].as_array() else {
                return tool_err("`browser_fill_form` requires a `fields` array");
            };
            if arr.is_empty() {
                return tool_err("`fields` array must not be empty");
            }
            let stop_on_error = args["stop_on_error"].as_bool().unwrap_or(true);
            let mut resolved: Vec<(String, String, String)> = Vec::with_capacity(arr.len());
            for (i, item) in arr.iter().enumerate() {
                let target = item["ref_id"]
                    .as_str()
                    .or_else(|| item["selector"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let Some(target) = target else {
                    return tool_err(format!("field {i} requires `ref_id` or `selector`"));
                };
                let (payload, safe_label) = match resolve_browser_type_payload(item) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                resolved.push((target, payload, safe_label));
            }
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let pairs: Vec<(String, String)> = resolved
                .iter()
                .map(|(t, p, _)| (t.clone(), p.clone()))
                .collect();
            let mut session = shared.lock().await;
            let results = session.fill_form(&pairs, stop_on_error).await;
            session.drain_events().await;
            let sanitized: Vec<Value> = results
                .into_iter()
                .zip(resolved.iter())
                .map(|(r, (_, payload, safe_label))| {
                    let is_secret = safe_label.starts_with("<secret:");
                    let note = if is_secret {
                        if r.ok {
                            format!("typed {safe_label}")
                        } else {
                            redact_secret_error(&r.note, payload, safe_label)
                        }
                    } else {
                        r.note
                    };
                    json!({ "target": r.target, "ok": r.ok, "note": note })
                })
                .collect();
            let all_ok = sanitized.iter().all(|v| v["ok"].as_bool() == Some(true));
            let mut out = json!({ "ok": all_ok, "count": sanitized.len(), "results": sanitized });
            attach_state_changes(&mut out, &mut session);
            tool_ok(out)
        }
        "browser_extract" => {
            let sid = sid_arg.unwrap_or("default");
            let req = match extract_req_from_args(args) {
                Ok(r) => r,
                Err(e) => return e,
            };
            let shared = match get_browser_session(sid) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut session = shared.lock().await;
            match session.extract_structured(&req).await {
                Ok(data) => tool_ok(json!({ "ok": true, "mode": req.mode, "data": data })),
                Err(e) => tool_err(e),
            }
        }
        "browser_batch_extract" => {
            let Some(url_arr) = args["urls"].as_array() else {
                return tool_err("`browser_batch_extract` requires a `urls` array");
            };
            let urls: Vec<String> = url_arr
                .iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
                .collect();
            if urls.is_empty() {
                return tool_err("`browser_batch_extract` requires a non-empty `urls` array");
            }
            if urls.len() > 8 {
                return tool_err("`browser_batch_extract` supports at most 8 URLs per call");
            }
            let req = match extract_req_from_args(args) {
                Ok(r) => r,
                Err(e) => return e,
            };
            if let Some(e) = gate_mutating_browser_action(name) {
                return e;
            }
            let existing: std::collections::HashSet<String> = browser_sessions()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .keys()
                .cloned()
                .collect();
            let plan = match plan_batch_session(sid_arg, |s| existing.contains(s)) {
                Ok(p) => p,
                Err(msg) => return tool_err(msg),
            };
            match plan {
                BatchSessionPlan::Existing(sid) => {
                    let shared = match get_browser_session(&sid) {
                        Ok(s) => s,
                        Err(e) => return e,
                    };
                    let mut session = shared.lock().await;
                    match session.batch_extract_urls(&urls, &req).await {
                        Ok(results) => summarize_batch_results(results),
                        Err(e) => tool_err(format!("{e:#}")),
                    }
                }
                BatchSessionPlan::Ephemeral => {
                    // Standalone batch read with no pre-opened session: spin up a
                    // temporary headless browser and always close it afterwards.
                    let opts = cua_engine_browser::LaunchOptions {
                        headed: false,
                        start_url: None,
                        transport: Some(cua_engine_browser::BrowserTransport::Ephemeral),
                        ..Default::default()
                    };
                    let mut session = match cua_engine_browser::launch(opts).await {
                        Ok(s) => s,
                        Err(e) => {
                            return tool_err(format!(
                                "failed to launch temporary browser for batch extract: {e:#}"
                            ))
                        }
                    };
                    let batch_res = session.batch_extract_urls(&urls, &req).await;
                    let _ = session.close().await;
                    match batch_res {
                        Ok(results) => summarize_batch_results(results),
                        Err(e) => tool_err(format!("{e:#}")),
                    }
                }
            }
        }
        _ => tool_err(format!("unknown browser tool `{name}`")),
    }
}

fn attach_state_changes(payload: &mut Value, session: &mut cua_engine_browser::BrowserSession) {
    let changes = session.take_state_changes();
    if !changes.is_empty() {
        payload["state_changes"] = json!(changes);
    }
}

const CONCRETE_EXTRACT_MODES: [&str; 4] = ["tables", "fields", "links", "text"];

#[derive(Debug, Clone, PartialEq, Eq)]
enum BatchSessionPlan {
    Existing(String),
    Ephemeral,
}

/// Decide whether a batch extract reuses an already-open session or launches a
/// temporary headless browser. Explicit non-`default` unknown session ids are an
/// error (likely a typo) rather than silently spawning a fresh browser.
fn plan_batch_session(
    sid_arg: Option<&str>,
    session_exists: impl Fn(&str) -> bool,
) -> std::result::Result<BatchSessionPlan, String> {
    match sid_arg {
        Some(sid) => {
            if session_exists(sid) {
                Ok(BatchSessionPlan::Existing(sid.to_string()))
            } else if sid == "default" {
                Ok(BatchSessionPlan::Ephemeral)
            } else {
                Err(format!(
                    "unknown browser session `{sid}`; call `browser_open` first or omit `session_id` to use an automatic temporary session"
                ))
            }
        }
        None => Ok(BatchSessionPlan::Ephemeral),
    }
}

/// Aggregate per-URL results truthfully: top-level `ok` is true only when every
/// URL succeeded. Total failure (`succeeded == 0`) is also marked as an MCP error
/// (`isError: true`) so callers checking either `ok` or `isError` never see a
/// false success; partial success returns `isError: false` with `ok: false` and
/// `succeeded`/`failed` counts, matching `browser_fill_form` conventions.
fn summarize_batch_results(results: Vec<Value>) -> Value {
    let count = results.len();
    let succeeded = results
        .iter()
        .filter(|r| r["ok"].as_bool() == Some(true))
        .count();
    let failed = count.saturating_sub(succeeded);
    let all_ok = count > 0 && failed == 0;
    let payload = json!({
        "ok": all_ok,
        "count": count,
        "succeeded": succeeded,
        "failed": failed,
        "results": results,
    });
    if count > 0 && succeeded == 0 {
        tool_err(payload.to_string())
    } else {
        tool_ok(payload)
    }
}

fn extract_req_from_args(
    args: &Value,
) -> std::result::Result<cua_engine_browser::ExtractRequest, Value> {
    // `mode: "batch"` selects multi-URL dispatch (`urls`), not an extraction
    // format understood by the page evaluator. Use `extract_mode` when the caller
    // specifies the per-page format, and default batch to `text` (works on pages
    // without `<table>` elements); bare mode values pass through unchanged.
    let raw = args["extract_mode"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let m = args["mode"].as_str().unwrap_or("tables").trim();
            if m.eq_ignore_ascii_case("batch") {
                "text".to_string()
            } else {
                m.to_string()
            }
        });
    let mode = raw.to_ascii_lowercase();
    if !CONCRETE_EXTRACT_MODES.contains(&mode.as_str()) {
        return Err(tool_err(format!(
            "unsupported extract mode `{raw}`: expected tables|fields|links|text (pass `urls` or `mode: \"batch\"` to batch-extract URLs, with `extract_mode` for the per-page format)"
        )));
    }
    let limit = args["limit"].as_u64().unwrap_or(20) as usize;
    let selectors = args["selectors"].as_object().map(|map| {
        map.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect()
    });
    Ok(cua_engine_browser::ExtractRequest {
        mode,
        selectors,
        limit,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        browser_open_start_url, browser_tool_mutates_state, enforce_browser_manual_gate,
        extract_req_from_args, handle_browser_session_tool, plan_batch_session,
        summarize_batch_results, BatchSessionPlan,
    };
    use serde_json::json;

    #[test]
    fn browser_open_start_url_prefers_start_url_and_falls_back_to_url() {
        assert_eq!(
            browser_open_start_url(
                &json!({"start_url": "https://a.example", "url": "https://b.example"})
            ),
            Some("https://a.example")
        );
        assert_eq!(
            browser_open_start_url(&json!({"url": "  https://b.example/path  "})),
            Some("https://b.example/path")
        );
        assert_eq!(
            browser_open_start_url(&json!({"start_url": "   ", "url": "https://b.example"})),
            Some("https://b.example")
        );
        assert_eq!(browser_open_start_url(&json!({"start_url": " "})), None);
        assert_eq!(browser_open_start_url(&json!({})), None);
    }

    #[tokio::test]
    async fn browser_open_url_alias_is_scheme_validated() {
        let js_res =
            handle_browser_session_tool("browser_open", &json!({"url": "javascript:alert(1)"}))
                .await;
        assert_eq!(js_res["isError"].as_bool(), Some(true));

        let file_res = handle_browser_session_tool(
            "browser_open",
            &json!({"url": "file:///C:/Windows/win.ini"}),
        )
        .await;
        assert_eq!(file_res["isError"].as_bool(), Some(true));
    }

    #[test]
    fn browser_side_effect_tools_are_classified_for_manual_hold_gate() {
        for mutating in [
            "browser_open",
            "browser_close",
            "browser_navigate",
            "browser_click",
            "browser_type",
            "browser_fill_form",
            "browser_batch_extract",
        ] {
            assert!(
                browser_tool_mutates_state(mutating),
                "{mutating} must be gated by check_agent_control"
            );
        }
        // Read-only tools stay usable during manual takeover, matching `sense`.
        for read_only in [
            "browser_state",
            "browser_extract",
            "browser_console",
            "browser_network",
        ] {
            assert!(
                !browser_tool_mutates_state(read_only),
                "{read_only} should remain readable under manual_hold"
            );
        }
    }

    #[test]
    fn extract_req_from_args_normalizes_batch_selector() {
        // `mode: "batch"` is a dispatch selector, never forwarded to the page JS builder.
        let req = extract_req_from_args(&json!({
            "mode": "batch",
            "urls": ["https://a.example"]
        }))
        .expect("batch selector must normalize to a valid mode");
        assert_eq!(req.mode, "text");
        assert_eq!(req.limit, 20);

        // Explicit `extract_mode` overrides the default inner format.
        let links = extract_req_from_args(&json!({
            "mode": "batch",
            "extract_mode": "links",
            "urls": ["https://a.example"]
        }))
        .unwrap();
        assert_eq!(links.mode, "links");

        // Bare `extract_mode` also works when caller omitted `mode`.
        let tables = extract_req_from_args(&json!({
            "extract_mode": "tables",
            "urls": ["https://a.example"]
        }))
        .unwrap();
        assert_eq!(tables.mode, "tables");

        // Existing non-batch behavior is preserved.
        assert_eq!(
            extract_req_from_args(&json!({"mode": "tables"}))
                .unwrap()
                .mode,
            "tables"
        );
        assert_eq!(extract_req_from_args(&json!({})).unwrap().mode, "tables");

        // Invalid explicit format is rejected up front with a clear message.
        let bad = extract_req_from_args(&json!({
            "mode": "batch",
            "extract_mode": "nonsense"
        }))
        .unwrap_err();
        assert_eq!(bad["isError"].as_bool(), Some(true));
        let msg = bad["content"][0]["text"].as_str().unwrap_or("");
        assert!(msg.contains("unsupported extract mode"), "{msg}");
    }

    #[test]
    fn plan_batch_session_handles_existing_missing_and_default() {
        let known = |s: &str| s == "s1";
        assert_eq!(
            plan_batch_session(Some("s1"), known).unwrap(),
            BatchSessionPlan::Existing("s1".into())
        );
        assert_eq!(
            plan_batch_session(None, known).unwrap(),
            BatchSessionPlan::Ephemeral
        );
        assert_eq!(
            plan_batch_session(Some("default"), known).unwrap(),
            BatchSessionPlan::Ephemeral
        );
        let err = plan_batch_session(Some("typo_sid"), known).unwrap_err();
        assert!(err.contains("unknown browser session `typo_sid`"), "{err}");
    }

    #[test]
    fn summarize_batch_results_is_never_false_success() {
        // All succeed -> isError=false, ok=true.
        let ok_res = summarize_batch_results(vec![
            json!({"url": "https://a.example", "ok": true, "data": "A"}),
            json!({"url": "https://b.example", "ok": true, "data": "B"}),
        ]);
        assert_eq!(ok_res["isError"].as_bool(), Some(false));
        let ok_text: serde_json::Value =
            serde_json::from_str(ok_res["content"][0]["text"].as_str().unwrap_or("{}")).unwrap();
        assert_eq!(ok_text["ok"], json!(true));
        assert_eq!(ok_text["succeeded"], json!(2));
        assert_eq!(ok_text["failed"], json!(0));

        // Partial failure -> isError=false (like browser_fill_form), ok=false, counts correct.
        let part_res = summarize_batch_results(vec![
            json!({"url": "https://a.example", "ok": true, "data": "A"}),
            json!({"url": "https://bad.invalid", "ok": false, "error": "chrome-error ERR_NAME_NOT_RESOLVED"}),
        ]);
        assert_eq!(part_res["isError"].as_bool(), Some(false));
        let part_text: serde_json::Value =
            serde_json::from_str(part_res["content"][0]["text"].as_str().unwrap_or("{}")).unwrap();
        assert_eq!(part_text["ok"], json!(false));
        assert_eq!(part_text["succeeded"], json!(1));
        assert_eq!(part_text["failed"], json!(1));
        assert!(part_text["results"][1]["error"]
            .as_str()
            .unwrap_or("")
            .contains("ERR_NAME_NOT_RESOLVED"));

        // Total failure -> BOTH isError=true and ok=false, error details preserved.
        let fail_res = summarize_batch_results(vec![
            json!({"url": "https://bad1.invalid", "ok": false, "error": "load failed"}),
            json!({"url": "https://bad2.invalid", "ok": false, "error": "load failed"}),
        ]);
        assert_eq!(fail_res["isError"].as_bool(), Some(true));
        let fail_text: serde_json::Value =
            serde_json::from_str(fail_res["content"][0]["text"].as_str().unwrap_or("{}")).unwrap();
        assert_eq!(fail_text["ok"], json!(false));
        assert_eq!(fail_text["succeeded"], json!(0));
        assert_eq!(fail_text["failed"], json!(2));
        assert_eq!(fail_text["count"], json!(2));
        assert_eq!(
            fail_text["results"][0]["error"].as_str().unwrap_or(""),
            "load failed"
        );
    }

    #[test]
    fn manual_hold_gate_blocks_mutating_tools_and_allows_read_only_without_touching_globals() {
        let human_hold = || Err("control_held_by_human: human holds control".to_string());
        for tool in [
            "browser_open",
            "browser_close",
            "browser_navigate",
            "browser_click",
            "browser_type",
            "browser_fill_form",
            "browser_batch_extract",
        ] {
            let err = enforce_browser_manual_gate(tool, human_hold)
                .expect_err("mutating browser tool must be refused under human hold");
            assert!(err.contains("control_held_by_human"), "{tool}: {err}");
            assert!(err.contains(tool), "error names the blocked action: {err}");

            // When agent has control, the gate lets the action proceed.
            assert!(enforce_browser_manual_gate(tool, || Ok(())).is_ok());
        }

        // Read-only tools never invoke the human-control check (so they are never blocked).
        for read_tool in [
            "browser_state",
            "browser_extract",
            "browser_console",
            "browser_network",
        ] {
            assert!(
                enforce_browser_manual_gate(read_tool, human_hold).is_ok(),
                "{read_tool} must pass gate even while human holds control"
            );
        }

        // Also verify supervisor stop error code is preserved verbatim.
        let stopped_err = enforce_browser_manual_gate("browser_click", || {
            Err("control_stopped_by_human: supervision stopped".to_string())
        })
        .unwrap_err();
        assert!(stopped_err.contains("control_stopped_by_human"));
    }
}
