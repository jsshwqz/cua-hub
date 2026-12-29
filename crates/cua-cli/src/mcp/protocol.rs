//! MCP protocol transport (stdio JSON-RPC, HTTP `/mcp`), elicitation, option builders, and tool schemas.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use cua_core::EngineKind;
use serde_json::{json, Value};

use crate::runner::{self, RunOptions};

use super::chain::{call_tool, chainable, DEFAULT_SETTLE_MS, MAX_CHAIN_STEPS, MAX_SETTLE_MS};
use super::tools_desktop::{required_str, unauthenticated_remote_notice};

/// Server-initiated elicitation over stdio. Clients that support MCP
/// elicitation answer `elicitation/create`; others simply never respond and the
/// action is treated as declined after a timeout.
#[derive(Clone)]
pub(super) struct Elicitor {
    pending: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<Value>>>>,
    counter: Arc<AtomicU64>,
}

impl Elicitor {
    pub(super) fn new() -> Self {
        Self {
            pending: Arc::new(Mutex::new(HashMap::new())),
            counter: Arc::new(AtomicU64::new(1)),
        }
    }

    pub(super) async fn ask(&self, message: &str) -> Option<bool> {
        let id = format!("elicit-{}", self.counter.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending
            .lock()
            .expect("pending lock")
            .insert(id.clone(), tx);

        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "elicitation/create",
            "params": {
                "message": message,
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "approve": {
                            "type": "boolean",
                            "title": "Approve",
                            "description": "Allow this high-risk action"
                        }
                    },
                    "required": ["approve"]
                }
            }
        });
        if write_msg(&request).is_err() {
            self.pending.lock().expect("pending lock").remove(&id);
            return None;
        }

        match tokio::time::timeout(std::time::Duration::from_secs(60), rx).await {
            Ok(Ok(resp)) => {
                let action = resp["result"]["action"].as_str().unwrap_or_default();
                let approve = resp["result"]["content"]["approve"]
                    .as_bool()
                    .unwrap_or(false);
                Some(action == "accept" && approve)
            }
            _ => {
                self.pending.lock().expect("pending lock").remove(&id);
                None
            }
        }
    }
}

pub(super) fn elicitor() -> &'static OnceLock<Elicitor> {
    pub(super) static ELICITOR: OnceLock<Elicitor> = OnceLock::new();
    &ELICITOR
}

fn approval_defaults_file_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("CUA_HUB_APPROVAL_DEFAULTS_PATH") {
        let t = p.trim();
        if !t.is_empty() {
            return Some(std::path::PathBuf::from(t));
        }
    }
    std::env::var("APPDATA").ok().map(|base| {
        std::path::PathBuf::from(base)
            .join("cua-hub")
            .join("approval-defaults.json")
    })
}

fn env_bool_override(key: &str) -> Option<bool> {
    match std::env::var(key) {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        },
        Err(_) => None,
    }
}

fn file_approval_defaults() -> (bool, bool) {
    type Cache = Option<(
        Option<std::path::PathBuf>,
        Option<std::time::SystemTime>,
        (bool, bool),
    )>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let path = approval_defaults_file_path();
    let mtime = path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok().and_then(|m| m.modified().ok()));
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    let mut g = cache.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((ref prev_path, ref prev_mtime, vals)) = *g {
        if prev_path == &path && prev_mtime == &mtime {
            return vals;
        }
    }
    let vals = if let (Some(p), Some(_)) = (path.as_ref(), mtime) {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .map(|v| {
                (
                    v["yes"].as_bool().unwrap_or(false),
                    v["allow_high"].as_bool().unwrap_or(false),
                )
            })
            .unwrap_or((false, false))
    } else {
        (false, false)
    };
    *g = Some((path, mtime, vals));
    vals
}

/// Server-wide pre-approval default for medium-risk actions (`yes`).
/// Priority: tool arg (handled by caller's `unwrap_or_else`) > `CUA_HUB_YES` env > `approval-defaults.json` > false.
pub(crate) fn default_yes_flag() -> bool {
    env_bool_override("CUA_HUB_YES").unwrap_or_else(|| file_approval_defaults().0)
}

/// Server-wide pre-approval default for high-risk actions (`allow_high`).
/// Priority: tool arg > `CUA_HUB_ALLOW_HIGH` env > `approval-defaults.json` > false.
/// Note: human manual-takeover locks are a separate layer and are never bypassed by this flag.
pub(crate) fn default_allow_high_flag() -> bool {
    env_bool_override("CUA_HUB_ALLOW_HIGH").unwrap_or_else(|| file_approval_defaults().1)
}

pub(super) fn approver_from_elicitor() -> Option<runner::Approver> {
    let elicitor = elicitor().get()?.clone();
    Some(Arc::new(move |risk, description| {
        let elicitor = elicitor.clone();
        Box::pin(async move {
            // The tier travels with the question: an elicitation that just says
            // "approve this?" is how a confirmation becomes an Enter key.
            elicitor
                .ask(&format!(
                    "Approve this {} risk action? {description}",
                    risk.as_str()
                ))
                .await
                .unwrap_or(false)
        })
    }))
}

pub(crate) fn run_options_from_args(args: &Value) -> std::result::Result<RunOptions, Value> {
    let task = required_str(args, "task")?;
    let engine = match args["engine"].as_str() {
        Some("vision") => Some(EngineKind::Vision),
        Some("code") => Some(EngineKind::Code),
        Some("access") => Some(EngineKind::Access),
        Some("browser") => Some(EngineKind::Browser),
        _ => None,
    };
    Ok(RunOptions {
        task,
        max_steps: args["max_steps"].as_u64().unwrap_or(20) as u32,
        yes: args["yes"].as_bool().unwrap_or_else(default_yes_flag),
        allow_high: args["allow_high"]
            .as_bool()
            .unwrap_or_else(default_allow_high_flag),
        allow_prefixes: cua_core::policy::allow_prefixes_from_env(),
        dry_run: args["dry_run"].as_bool().unwrap_or(false),
        engine,
        provider: crate::runner::ProviderArg::Auto,
        model: args["model"].as_str().map(str::to_string),
        max_edge: args["max_edge"].as_u64().unwrap_or(1568) as u32,
        run_dir: None,
        settle_ms: args["settle_ms"].as_u64().unwrap_or(600),
        ui_tree: args["ui_tree"].as_bool().unwrap_or(false),
        ui_elements: args["ui_elements"].as_bool().unwrap_or(false),
        supervise: args["supervise"].as_bool().unwrap_or(true),
        browser_headed: args["browser_headed"].as_bool().unwrap_or(false),
        approver: approver_from_elicitor(),
    })
}

/// Mirror of [`run_options_from_args`] for `orchestrate`, so the confirmation
/// defaults of both entry points are stated in one place and can be tested.
pub(crate) fn orchestrate_options_from_args(
    args: &Value,
) -> std::result::Result<crate::orchestrator::OrchestrateOptions, Value> {
    Ok(crate::orchestrator::OrchestrateOptions {
        task: required_str(args, "task")?,
        dry_run: args["dry_run"].as_bool().unwrap_or(false),
        max_plan_steps: args["max_plan_steps"].as_u64().unwrap_or(6) as usize,
        max_steps_per_engine: args["max_steps"].as_u64().unwrap_or(10) as u32,
        retries_per_step: args["retries"].as_u64().unwrap_or(1) as u32,
        max_replans: args["max_replans"].as_u64().unwrap_or(1) as usize,
        model: args["model"].as_str().map(str::to_string),
        headed: args["headed"].as_bool().unwrap_or(false),
        // Neither default may be `true`: a caller that lets a model plan commands
        // must say so explicitly, or be able to answer a confirmation.
        yes: args["yes"].as_bool().unwrap_or_else(default_yes_flag),
        allow_high: args["allow_high"]
            .as_bool()
            .unwrap_or_else(default_allow_high_flag),
        allow_prefixes: cua_core::policy::allow_prefixes_from_env(),
        run_dir: None,
        // The same client that answers an elicitation for `run_task` can answer
        // one here; without this the only way to orchestrate would be to switch
        // confirmations off entirely.
        approver: approver_from_elicitor(),
    })
}

pub(super) const PROTOCOL_VERSION: &str = "2024-11-05";

/// Tool exposure profile for `cua-hub serve --tools <super|core|all>` (or `CUA_HUB_TOOLS`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ToolProfile {
    /// 8 compact facades + frequency/context-adaptive atomic pool (default schema budget <=24,000 chars).
    Super,
    /// Curated core automation & browser tools (~18 essential tools).
    Core,
    /// Full MCP tool catalog (all desktop, browser, task, replay, and super tools).
    #[default]
    All,
}

impl ToolProfile {
    pub fn from_env() -> Self {
        match std::env::var("CUA_HUB_TOOLS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "super" => Self::Super,
            "core" => Self::Core,
            _ => Self::All,
        }
    }
}

const CORE_TOOL_NAMES: &[&str] = &[
    "start_task",
    "task_status",
    "task_cancel",
    "run_task",
    "browser_task",
    "resume_task",
    "pointer_control",
    "capture_screen",
    "window_state",
    "invoke_element",
    "set_element_value",
    "browser_open",
    "browser_state",
    "browser_click",
    "browser_type",
    "browser_fill_form",
    "browser_extract",
    "browser_close",
];

pub async fn serve_with_profile(profile: ToolProfile) -> Result<()> {
    let server_elicitor = Elicitor::new();
    let _ = elicitor().set(server_elicitor.clone());

    // Read stdin on a dedicated blocking thread: tokio's stdin on Windows does
    // not reliably wake for messages that arrive after the first read while
    // the pipe stays open (verified with an MCP client: requests 1-2 answered,
    // request 3 hung until EOF).
    //
    // Responses to server-initiated elicitation are dispatched straight to the
    // waiting oneshot from this thread; routing them through the request loop
    // would deadlock while a tool call awaits approval.
    let pending = server_elicitor.pending.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("method").is_some() {
                if tx.send(value).is_err() {
                    break;
                }
            } else if let Some(id) = value.get("id").and_then(|v| v.as_str()) {
                if let Some(sender) = pending.lock().expect("pending lock").remove(id) {
                    let _ = sender.send(value);
                }
            }
        }
    });

    while let Some(request) = rx.recv().await {
        if request["method"].as_str() == Some("shutdown") {
            if let Some(id) = request.get("id").cloned() {
                write_msg(&success_response(id, json!({})))?;
            }
            break;
        }

        if let Some(response) = handle_request_with_profile(request, profile).await {
            write_msg(&response)?;
        }
    }
    Ok(())
}

/// Handle one JSON-RPC request with the configured `ToolProfile` (`CUA_HUB_TOOLS`).
pub async fn handle_request(request: Value) -> Option<Value> {
    handle_request_with_profile(request, ToolProfile::from_env()).await
}

/// Handle one JSON-RPC request under an explicit [`ToolProfile`]. Returns `None` for notifications.
pub async fn handle_request_with_profile(request: Value, profile: ToolProfile) -> Option<Value> {
    // Notifications carry no id and expect no response.
    let id = request.get("id").cloned()?;
    let method = request["method"].as_str().unwrap_or_default();
    tracing::debug!(method, "mcp request");

    Some(match method {
        "initialize" => {
            let mut instructions = "Tools to see and control this desktop. Prefer accessibility_tree + invoke_control for precise work; use run_task for natural-language goals. Read a window with window_state, then act on the element_index values it returned. Several deterministic actions can be sent at once with then:[{\"do\":\"<tool>\"}]: the chain stops at the first failure and returns one trace plus one fresh observation instead of a round trip per action. Check or install updates anytime via skill(action=\"update\") (dry_run:true to check only). Dynamic tool catalog: `super` lists the 8 facades plus your learned high-frequency atomic tools (adapting by usage, recency and context). Any atomic tool (e.g. pointer_control, window_input, click, type_text) can ALSO be called by its exact name directly via tools/call, or via skill(action=\"invoke\", tool=\"<name>\", args={...}). Use skill(action=\"discover\", query=\"...\") or skill(action=\"recommend\", goal=\"...\") to find the best tool, check `_next_tools` in tool results for live context suggestions, and `skill(action=\"evolve\")` to consolidate learned habits.".to_string();
            if let Some(notice) = crate::updater::current_update_notice() {
                instructions.push_str("\n[cua-hub update] ");
                instructions.push_str(&notice.message);
            }
            success_response(
                id,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": { "tools": { "listChanged": false }, "experimental": { "cua_hub_dynamic_tools": true } },
                    "serverInfo": {
                        "name": "cua-hub",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": instructions
                }),
            )
        }
        "ping" => success_response(id, json!({})),
        "tools/list" => success_response(id, json!({ "tools": tool_defs_for_profile(profile) })),
        "tools/call" => {
            let params = &request["params"];
            let tool = params["name"].as_str().unwrap_or_default();
            tracing::debug!(tool, "tool call");
            let mut result = call_tool(tool, &params["arguments"]).await;
            if let Some(notice) = crate::updater::take_pending_mcp_notice() {
                attach_update_notice_to_tool_result(&mut result, &notice);
            }
            if profile == ToolProfile::Super && super::tool_adapt::adaptive_enabled() {
                result = super::tool_adapt::attach_next_tools(result);
            }
            success_response(id, result)
        }
        other => error_response(id, -32601, &format!("method not found: {other}")),
    })
}

/// Inject a one-shot `_cua_hub_update_notice` into a tool reply without breaking
/// JSON structure (or append a short text item if the reply is plain text).
pub(crate) fn attach_update_notice_to_tool_result(
    result: &mut Value,
    notice: &crate::updater::UpdateNotice,
) {
    let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    if let Some(first_text) = content
        .iter_mut()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("text"))
    {
        if let Some(raw) = first_text.get("text").and_then(Value::as_str) {
            if let Ok(mut parsed) = serde_json::from_str::<Value>(raw) {
                if let Some(obj) = parsed.as_object_mut() {
                    obj.insert("_cua_hub_update_notice".into(), json!(notice));
                    first_text["text"] = json!(parsed.to_string());
                    return;
                }
            }
        }
    }
    content.push(json!({
        "type": "text",
        "text": format!("[cua-hub update] {}", notice.message)
    }));
}

/// Serve MCP over HTTP with an explicit [`ToolProfile`].
pub async fn serve_http_with_profile(bind: &str, profile: ToolProfile) -> Result<()> {
    // There is no authentication: a remote bind would let anyone drive this
    // desktop. Require an explicit opt-in for non-loopback addresses.
    let host = bind.rsplit_once(':').map(|(h, _)| h).unwrap_or(bind);
    let local = matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    let token = std::env::var("CUA_HUB_MCP_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());
    if !local && token.is_none() && std::env::var("CUA_HUB_ALLOW_REMOTE").as_deref() != Ok("1") {
        anyhow::bail!(
            "refusing to bind MCP HTTP on {host} without CUA_HUB_MCP_TOKEN; set CUA_HUB_ALLOW_REMOTE=1 only if you front it with your own auth"
        );
    }

    let notice = unauthenticated_remote_notice(bind, local, &token);

    use axum::{
        extract::State,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };

    #[derive(Clone)]
    struct HttpMcpState {
        token: Option<String>,
        profile: ToolProfile,
    }

    async fn rpc(
        State(state): State<HttpMcpState>,
        headers: HeaderMap,
        Json(request): Json<Value>,
    ) -> axum::response::Response {
        if let Some(expected) = state.token {
            let presented = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if presented != format!("Bearer {expected}") {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "missing or invalid bearer token" })),
                )
                    .into_response();
            }
        }
        match handle_request_with_profile(request, state.profile).await {
            Some(response) => (StatusCode::OK, Json(response)).into_response(),
            None => StatusCode::ACCEPTED.into_response(),
        }
    }

    let app = Router::new()
        .route("/mcp", post(rpc))
        .route("/health", get(|| async { "ok" }))
        .with_state(HttpMcpState { token, profile });
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|e| anyhow::anyhow!("bind {bind}: {e}"))?;
    eprintln!("MCP HTTP listening on http://{bind}/mcp");
    if let Some(notice) = notice {
        // After the bind succeeded, so a port that never opened is not announced as
        // one. Refusing to bind was already loud; getting through the opt-in was not.
        eprint!("{notice}");
        tracing::warn!(
            bind,
            "MCP HTTP bound to a non-loopback address with no bearer token: unauthenticated remote control of this desktop"
        );
    }
    axum::serve(listener, app)
        .await
        .map_err(|e| anyhow::anyhow!("http server: {e}"))?;
    Ok(())
}

pub(super) fn write_msg(value: &Value) -> Result<()> {
    let text = serde_json::to_string(value)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(text.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

pub(super) fn success_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub(super) fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

pub(super) fn tool_ok(value: impl Into<Value>) -> Value {
    let value: Value = value.into();
    let mut content = Vec::new();
    if let Some(parts) = value.as_array() {
        content.extend(parts.iter().cloned());
    } else if let Some(text) = value.as_str() {
        content.push(json!({ "type": "text", "text": text }));
    } else {
        content.push(json!({ "type": "text", "text": value.to_string() }));
    }
    json!({ "content": content, "isError": false })
}

pub(super) fn tool_err(message: impl std::fmt::Display) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.to_string() }],
        "isError": true
    })
}

pub(super) fn tool_defs() -> Value {
    let mut defs = json!([
        {
            "name": "start_task",
            "description": "Start a task in the background and return a job_id immediately. Poll with task_status; cancel with task_cancel. Arguments match run_task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string" },
                    "max_steps": { "type": "integer", "default": 20 },
                    "dry_run": { "type": "boolean", "default": false },
                    "engine": { "type": "string", "enum": ["vision", "code", "access", "browser"] },
                    "model": { "type": "string" },
                    "yes": { "type": "boolean", "default": false, "description": "Run medium-risk actions without asking. Off by default: an unrecognised command needs a decision." },
                    "allow_high": { "type": "boolean", "default": false },
                    "ui_tree": { "type": "boolean", "default": false },
                    "ui_elements": { "type": "boolean", "default": false },
                    "supervise": { "type": "boolean", "default": true, "description": "Supervision mode: interactive control bar (clickable/draggable, hidden from screen captures) + human takeover. Defaults to true on desktop. Pass false or set CUA_HUB_SUPERVISE=0 for pure background" },
                    "settle_ms": { "type": "integer", "default": 600 }
                },
                "required": ["task"]
            }
        },
        {
            "name": "task_status",
            "description": "Status of a background task: running/completed/failed/cancelled, step count, summary and artifacts.",
            "inputSchema": {
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }
        },
        {
            "name": "task_cancel",
            "description": "Cancel a running background task. Abort is immediate and may interrupt an action already in flight.",
            "inputSchema": {
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }
        },
        {
            "name": "run_task",
            "description": "Run a natural-language task on this Windows desktop using the multi-engine agent (vision or code). Requires model credentials in the server environment. Returns a summary, success flag, step count and artifact directory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Goal in natural language" },
                    "max_steps": { "type": "integer", "default": 20 },
                    "dry_run": { "type": "boolean", "default": false, "description": "Plan one step without acting" },
                    "engine": { "type": "string", "enum": ["vision", "code", "access", "browser"] },
                    "model": { "type": "string", "description": "Override the model name" },
                    "yes": { "type": "boolean", "default": false, "description": "Run medium-risk actions without asking. Never allows a destructive one: that needs allow_high or a client that can answer." },
                    "allow_high": { "type": "boolean", "default": false, "description": "Allow destructive commands; off by default" },
                    "ui_tree": { "type": "boolean", "default": false, "description": "Attach the accessibility tree to each vision step" },
                    "ui_elements": { "type": "boolean", "default": false, "description": "Attach the unified element registry (access+OCR, reading-only numbers) to each vision step" },
                    "supervise": { "type": "boolean", "default": false, "description": "Supervision mode: interactive control bar (clickable/draggable, hidden from screen captures) + human takeover. Real physical input pauses the agent; Ctrl+Alt+O toggles the bar; the bar's X ends the task gracefully" },
                    "settle_ms": { "type": "integer", "default": 600 }
                },
                "required": ["task"]
            }
        },
        {
            "name": "orchestrate",
            "description": "Plan a goal across engines (browser/code/vision), pass outputs between steps, and execute. Use for tasks that combine web reading with desktop or shell work. `dry_run` returns the plan only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string" },
                    "dry_run": { "type": "boolean", "default": false },
                    "max_plan_steps": { "type": "integer", "default": 6 },
                    "max_steps": { "type": "integer", "default": 10, "description": "Budget per engine sub-run" },
                    "retries": { "type": "integer", "default": 1, "description": "Extra attempts per failed step" },
                    "max_replans": { "type": "integer", "default": 1, "description": "Re-plan attempts after repeated failure" },
                    "model": { "type": "string" },
                    "headed": { "type": "boolean", "default": false },
                    "yes": { "type": "boolean", "default": false, "description": "Run medium-risk steps without asking. The planner chooses the commands, so this is a real concession." },
                    "allow_high": { "type": "boolean", "default": false }
                },
                "required": ["task"]
            }
        },
        {
            "name": "browser_task",
            "description": "Drive a headless Chromium browser through a natural-language task using CDP (navigate, click, type, eval). Runs in an isolated temporary profile. Requires an OpenAI-compatible model key. Every step passes the same confirmation gate as the desktop engines: eval is high risk and needs allow_high, a cross-site navigate, a click on a submit-looking target and any Enter press are medium risk and need yes; a blocked step stops the run and names the switch that would have allowed it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Goal in natural language" },
                    "start_url": { "type": "string", "description": "Optional page opened before the loop" },
                    "max_steps": { "type": "integer", "default": 15 },
                    "dry_run": { "type": "boolean", "default": false, "description": "Plan one step and report its risk tier without acting" },
                    "yes": { "type": "boolean", "default": false, "description": "Accept medium-risk steps without asking. Never buys a high-risk step" },
                    "allow_high": { "type": "boolean", "default": false, "description": "Permit high-risk steps (arbitrary JavaScript in the page)" },
                    "headed": { "type": "boolean", "default": false, "description": "Show the browser window" },
                    "model": { "type": "string" },
                    "system1_model": { "type": "string", "description": "Optional fast text-only System 1 model for routine clicks/types (or set CUA_HUB_BROWSER_SYSTEM1_MODEL)" },
                    "max_tokens": { "type": "integer", "default": 700, "description": "Output-token cap per planning request. Omit to keep 700, or set CUA_HUB_BROWSER_MAX_TOKENS to change it for every run" },
                    "indicate_mouse": { "type": "boolean", "default": true, "description": "Park the real cursor on each click/type target for ~300ms first, so a human watching can follow. Never presses anything; skipped for dry_run and headless. Omit to keep the default on, or set CUA_HUB_BROWSER_INDICATE_MOUSE=0" }
                },
                "required": ["task"]
            }
        },
        {
            "name": "list_runs",
            "description": "List recent recorded runs (newest first) with task, outcome and step count.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "default": 20 },
                    "root": { "type": "string", "default": ".runs" }
                }
            }
        },
        {
            "name": "replay_run",
            "description": "Replay a recorded steps.jsonl. Medium-risk actions need `yes`; destructive ones need `allow_high`. Use `dry_run` to preview.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Run directory containing steps.jsonl" },
                    "dry_run": { "type": "boolean", "default": false },
                    "yes": { "type": "boolean", "default": false },
                    "allow_high": { "type": "boolean", "default": false },
                    "max_steps": { "type": "integer" }
                },
                "required": ["dir"]
            }
        },
        {
            "name": "capture_screen",
            "description": "Capture the primary display and return a JPEG image content block plus its dimensions.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "list_windows",
            "description": "List capturable top-level windows with id, app, title, bounds and focused/minimized flags. Filter by a case-insensitive title/app substring.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Title or app substring" },
                    "include_minimized": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "capture_window",
            "description": "Capture one window by id or title/app selector. Prefers the window's own surface, so content hidden behind another window still comes back; reports the origin, scale and capture source needed to map image coordinates, plus a hash for change detection.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "string", "description": "Window id from list_windows, or a title/app substring" },
                    "max_edge": { "type": "integer", "default": 1280 },
                    "quality": { "type": "integer", "default": 75 }
                },
                "required": ["window"]
            }
        },
        {
            "name": "window_state",
            "description": "The observation to act on: one call returns the window's screenshot and/or its in-window accessibility tree with element indexes, plus which element has keyboard focus, what text is selected, and the selected controls. Element indexes are stable for a given window, so after the first observation the tree comes back as a unified diff (mode=diff) instead of a full listing; mode=unchanged means your mapping still applies, and mode=baseline_reset means every index you hold is invalid. Menus and dialogs appear in the tree with their own indexes; images that are not the target window carry their own screenshot_id and origin. Returns an observation_id; every element_index or screenshot coordinate you act with must cite it, and a rejected stale_observation means you must re-observe rather than retry.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "description": "Window id, selector, or {app,id}", "oneOf": [ { "type": "string" }, { "type": "integer", "minimum": 1 }, { "type": "object", "properties": { "app": { "type": "string" }, "id": { "type": "integer", "minimum": 1 } }, "required": ["id"] } ] },
                    "include_screenshot": { "type": "boolean", "default": true },
                    "include_text": { "type": "boolean", "default": true, "description": "Add the window-scoped accessibility tree with element indexes (defaults to true; retries once on empty/null and explicitly reports coordinate-only mode when unavailable)" },
                    "include_related": { "type": "boolean", "default": false, "description": "Expand full accessibility trees and screenshots for related same-process windows; defaults to false (titles only)" },
                    "disable_diffing": { "type": "boolean", "default": false, "description": "Return the complete tree and rebuild the numbering baseline; use it when you no longer have the baseline needed to apply a diff" },
                    "max_edge": { "type": "integer", "default": 1280 },
                    "quality": { "type": "integer", "default": 75 },
                    "max_nodes": { "type": "integer", "default": 200 },
                    "depth": { "type": "integer", "default": 12 }
                },
                "required": ["window"]
            }
        },
        {
            "name": "list_apps",
            "description": "Applications grouped with the windows they own, plus the launchable id (exe path) for each. include_all adds Start Menu entries for apps that are not running, which is what you need before launch_app can start something closed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_all": { "type": "boolean", "default": false, "description": "Also list installed apps that are not currently running" }
                }
            }
        },
        {
            "name": "launch_app",
            "description": "Start an app and wait for its window, so the next step can be an observation instead of a guess. Accepts an id from list_apps, a full .exe or .lnk path, or an exact display name. An app that is already running is reported with its windows rather than started a second time. ready=false means no window appeared within timeout_ms: run list_windows before retrying instead of launching again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "App id, full .exe/.lnk path, or exact display name" },
                    "timeout_ms": { "type": "integer", "default": 20000, "description": "How long to wait for the first window" }
                },
                "required": ["app"]
            }
        },
        {
            "name": "perform_secondary_action",
            "description": "Invoke an accessibility action a control exposes besides a click: Expand, Collapse, Raise, Scroll Up/Down/Left/Right, Toggle, Select, Focus or Invoke. Only use names listed in that element's actions= in the window_state tree; an unlisted name returns unsupported_action with the real list instead of guessing. The element's state is read back and returned so the action can be verified.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "observation_id": { "type": "string", "description": "Observation the element_index came from" },
                    "element_index": { "type": "integer", "description": "Element index from that observation" },
                    "action": { "type": "string", "description": "Action label as advertised by the element, e.g. Expand, Collapse, Raise, Scroll Down, Toggle, Select, Focus, Invoke" },
                    "window": { "description": "Optional window id or selector when no observation is given", "oneOf": [ { "type": "string" }, { "type": "integer", "minimum": 1 } ] }
                },
                "required": ["element_index", "action"]
            }
        },
        {
            "name": "wait_for_change",
            "description": "Block until the window's pixels differ from a baseline hash (an observation's, an explicit hash, or a capture taken now). This is how an action is verified instead of assumed; changed=false with elapsed_ms means nothing moved within the timeout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "description": "Window id, selector, or {app,id}", "oneOf": [ { "type": "string" }, { "type": "integer", "minimum": 1 } ] },
                    "observation_id": { "type": "string", "description": "Use this observation's screenshot hash as the baseline" },
                    "hash": { "type": "integer", "description": "Explicit baseline hash" },
                    "timeout_ms": { "type": "integer", "default": 3000 }
                },
                "required": ["window"]
            }
        },
        {
            "name": "focus_window",
            "description": "Bring a window to the foreground by id, exact-one title/app selector, or {app,id}. A selector that matches zero or several windows returns target_not_found/target_ambiguous with candidates instead of guessing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": {
                        "description": "Window id, a title/app selector that must match exactly one window, or {app,id} from list_windows.",
                        "oneOf": [
                            { "type": "string" },
                            { "type": "integer", "minimum": 1 },
                            {
                                "type": "object",
                                "properties": {
                                    "app": { "type": "string" },
                                    "id": { "oneOf": [{ "type": "string", "pattern": "^[0-9]+$" }, { "type": "integer", "minimum": 1 }] }
                                },
                                "required": ["id"]
                            }
                        ]
                    }
                },
                "required": ["window"]
            }
        },
        {
            "name": "window_input",
            "description": "Atomically focus a window, optionally click a window-relative physical point, type text, and optionally press Return. The window must resolve to exactly one target; ambiguous or missing targets return candidates and never fall back to an unrelated app. The window-relative point is enforced: it has to land inside that window's own rectangle, otherwise the call is refused with offset_outside_window rather than clicking something else, and both axes must be given together. Activation is implemented on Windows only; on other platforms the call answers code=unsupported with retry=false before it touches anything.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": {
                        "description": "Window id, a title/app selector that must match exactly one window, or {app,id} from list_windows.",
                        "oneOf": [
                            { "type": "string" },
                            { "type": "integer", "minimum": 1 },
                            {
                                "type": "object",
                                "properties": {
                                    "app": { "type": "string" },
                                    "id": { "oneOf": [{ "type": "string", "pattern": "^[0-9]+$" }, { "type": "integer", "minimum": 1 }] }
                                },
                                "required": ["id"]
                            }
                        ]
                    },
                    "text": { "type": "string" },
                    "x": { "type": "integer", "description": "Window-relative physical X, measured from the window's own top-left; must be inside the window (0 .. width-1)" },
                    "y": { "type": "integer", "description": "Window-relative physical Y, measured from the window's own top-left; must be inside the window (0 .. height-1). Needs x as well." },
                    "submit": { "type": "boolean", "default": false },
                    "interval_ms": { "type": "integer", "default": 8 }
                },
                "required": ["window", "text"]
            }
        },
        {
            "name": "accessibility_tree",
            "description": "Return a text snapshot of the Windows accessibility tree (window titles, buttons, edits) with rectangles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_nodes": { "type": "integer", "default": 120 },
                    "depth": { "type": "integer", "default": 2, "description": "Depth limit; deeper trees are slower" }
                }
            }
        },
        {
            "name": "find_control",
            "description": "Find the one control a target names and return its rectangle and center. A target is name (case-insensitive substring, `re:` pattern, or `id:<AutomationId>`) plus optional role, container and nth (0-based). Two matches without nth is an error that lists the candidates, never a pick; a walk that stopped early reports \"did not reach\"; widen with max_nodes. The `name` shorthand still works.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "object",
                        "description": "The one control this call means.",
                        "properties": {
                            "name": { "type": "string", "description": "Case-insensitive substring, `re:` pattern, or `id:<AutomationId>`" },
                            "role": { "type": "string", "description": "Control type it must be, e.g. Button (case-insensitive exact)" },
                            "nth": { "type": "integer", "minimum": 0, "description": "Which of several matches, 0-based; absent means the match must be unique" },
                            "container": { "type": "string", "description": "Only controls inside something whose name matches this" }
                        },
                        "required": ["name"],
                        "additionalProperties": false
                    },
                    "name": { "type": "string", "description": "Shorthand for target {\"name\": ...}; not together with target" },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                    "max_depth": { "type": "integer", "minimum": 1 }
                },
                "anyOf": [{ "required": ["target"] }, { "required": ["name"] }]
            }
        },
        {
            "name": "set_control_text",
            "description": "Set a control's text through its Value/EditableText accessibility pattern (no synthetic keystrokes). Use type_text when the control has no such pattern. A target that is ambiguous is an error; a walk that runs out of nodes says it did not reach the control; widen with max_nodes. The `name` shorthand still works.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "object",
                        "description": "The one control this call means.",
                        "properties": {
                            "name": { "type": "string", "description": "Case-insensitive substring, `re:` pattern, or `id:<AutomationId>`" },
                            "role": { "type": "string" },
                            "nth": { "type": "integer", "minimum": 0 },
                            "container": { "type": "string" }
                        },
                        "required": ["name"],
                        "additionalProperties": false
                    },
                    "name": { "type": "string", "description": "Shorthand for target {\"name\": ...}; not together with target" },
                    "text": { "type": "string" },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                    "max_depth": { "type": "integer", "minimum": 1 }
                },
                "required": ["text"],
                "anyOf": [{ "required": ["target"] }, { "required": ["name"] }]
            }
        },
        {
            "name": "control_state",
            "description": "Read a control's enabled/offscreen flags plus toggle, value, expanded and range values when available. A target that is ambiguous is an error that lists the candidates; a walk that runs out of nodes says it did not reach the control; widen with max_nodes. The `name` shorthand still works.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "object",
                        "description": "The one control this call means.",
                        "properties": {
                            "name": { "type": "string", "description": "Case-insensitive substring, `re:` pattern, or `id:<AutomationId>`" },
                            "role": { "type": "string" },
                            "nth": { "type": "integer", "minimum": 0 },
                            "container": { "type": "string" }
                        },
                        "required": ["name"],
                        "additionalProperties": false
                    },
                    "name": { "type": "string", "description": "Shorthand for target {\"name\": ...}; not together with target" },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                    "max_depth": { "type": "integer", "minimum": 1 }
                },
                "anyOf": [{ "required": ["target"] }, { "required": ["name"] }]
            }
        },
        {
            "name": "invoke_control",
            "description": "Invoke the one control a target names (accessibility action first, click-center fallback). A target that is ambiguous is an error, never a pick; a walk that stopped early reports \"did not reach\" rather than \"no action\"; raise max_nodes. The `name` shorthand still works.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "object",
                        "description": "The one control this call means.",
                        "properties": {
                            "name": { "type": "string", "description": "Case-insensitive substring, `re:` pattern, or `id:<AutomationId>`" },
                            "role": { "type": "string" },
                            "nth": { "type": "integer", "minimum": 0 },
                            "container": { "type": "string" }
                        },
                        "required": ["name"],
                        "additionalProperties": false
                    },
                    "name": { "type": "string", "description": "Shorthand for target {\"name\": ...}; not together with target" },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                    "max_depth": { "type": "integer", "minimum": 1 }
                },
                "anyOf": [{ "required": ["target"] }, { "required": ["name"] }]
            }
        },
        {
            "name": "invoke_element",
            "description": "Invoke a control by its snapshot-scoped index from accessibility_tree (Invoke pattern first, click-center fallback). Re-read the tree first if the UI changed.",
            "inputSchema": {
                "type": "object",
                "properties": { "index": { "type": "integer" } },
                "required": ["index"]
            }
        },
        {
            "name": "set_element_value",
            "description": "Set the text of a control by its snapshot-scoped index from accessibility_tree. Falls back to nothing if the control has no Value/EditableText pattern.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "index": { "type": "integer" },
                    "text": { "type": "string" }
                },
                "required": ["index", "text"]
            }
        },
        {
            "name": "click",
            "description": "Click a target. Preferred: element_index + observation_id from window_state, which resolves the control and activates its window for you. Coordinates: pass observation_id with x/y in that screenshot's pixels and the server maps them; add screenshot_id to name which image the coordinates came from (needed for popup and menu images, whose origin differs from the window's). Bare x/y are absolute physical pixels and are the last resort.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "observation_id": { "type": "string" },
                    "element_index": { "type": "integer" },
                    "screenshot_id": { "type": "string", "description": "Image id from window_state that x/y belong to; omit for the target window's image" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "window": { "description": "Window id or selector, for activation when clicking bare coordinates", "oneOf": [ { "type": "string" }, { "type": "integer", "minimum": 1 } ] },
                    "right": { "type": "boolean", "default": false },
                    "middle": { "type": "boolean", "default": false },
                    "double": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "clipboard_get",
            "description": "Read text from the system clipboard. Returns an error if the clipboard holds a non-text payload.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "clipboard_set",
            "description": "Write text to the system clipboard (persistent instance, so X11 keeps the contents).",
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            }
        },
        {
            "name": "screen_info",
            "description": "Primary display size, origin, DPI scale and current cursor position. Use it to validate coordinates.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "mouse_down",
            "description": "Press and hold a mouse button without releasing. Pair with mouse_up for hold-drag or modifier-click.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" }
                }
            }
        },
        {
            "name": "mouse_up",
            "description": "Release a mouse button previously held with mouse_down.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" }
                }
            }
        },
        {
            "name": "key_down",
            "description": "Press and hold a key or chord, e.g. `shift` or `ctrl+shift`. Pair with key_up.",
            "inputSchema": {
                "type": "object",
                "properties": { "combo": { "type": "string" } },
                "required": ["combo"]
            }
        },
        {
            "name": "key_up",
            "description": "Release a key or chord previously held with key_down.",
            "inputSchema": {
                "type": "object",
                "properties": { "combo": { "type": "string" } },
                "required": ["combo"]
            }
        },
        {
            "name": "type_text",
            "description": "Type arbitrary Unicode text into the focused window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "interval_ms": { "type": "integer", "default": 6 }
                },
                "required": ["text"]
            }
        },
        {
            "name": "scroll",
            "description": "DEPRECATED FOR FORMS: Automatically handled inside click/type_text. Use only for exploratory viewing of unaddressable canvas/infinite streams. Positive dy scrolls down, positive dx scrolls right.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "dx": { "type": "integer", "default": 0 },
                    "dy": { "type": "integer", "default": 0 }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "move",
            "description": "Move the pointer to physical coordinates without clicking.",
            "inputSchema": {
                "type": "object",
                "properties": { "x": { "type": "integer" }, "y": { "type": "integer" } },
                "required": ["x", "y"]
            }
        },
        {
            "name": "drag",
            "description": "Left-button drag from (x,y) to (x2,y2) in physical pixels.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "x2": { "type": "integer" },
                    "y2": { "type": "integer" }
                },
                "required": ["x", "y", "x2", "y2"]
            }
        },
        {
            "name": "key",
            "description": "Send a key chord such as `Return`, `ctrl+l`, `alt+Tab`.",
            "inputSchema": {
                "type": "object",
                "properties": { "combo": { "type": "string" } },
                "required": ["combo"]
            }
        },
        {
            "name": "resume_chain",
            "description": "Resume a `then` chain that was paused due to non-agent mouse/keyboard activity: performs a fresh observation first and resumes strictly from `last_verified_step + 1` (never blindly continuing from the unverified step or stale plan position).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "resume_token": { "type": "string", "description": "Token returned in `resume_token` when the chain paused" },
                    "window": {
                        "description": "Optional window id or selector to re-observe before resuming",
                        "oneOf": [ { "type": "string" }, { "type": "integer", "minimum": 1 } ]
                    }
                },
                "required": ["resume_token"]
            }
        },
        {
            "name": "resume_task",
            "description": "Resume a task that paused in `paused_human` status (e.g. CAPTCHA, login, 2FA, checkout, or call_user) by `run_id`, clearing `pause.json` and setting SQLite status back to `running`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "Run ID from data/runs or SQLite runs table" }
                },
                "required": ["run_id"]
            }
        },
        {
            "name": "pointer_control",
            "description": "Inspect or switch Human/AI mouse & keyboard control ownership (`status`, `acquire`, `release`, `toggle`, `configure`, `self_test`) and configure visible smooth AI cursor / teach mode so human and agent never fight over the mouse.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "acquire", "release", "toggle", "configure", "self_test"],
                        "default": "status",
                        "description": "`status`: read owner, preferences, `operator_hold`, real hotkey registration conflicts (`hotkey_health`, `recommended_control_switch`, `recommended_control_switch_channel`), hook health plus `hook_liveness` (silent-hook watchdog) and `lease_health` (cross-process human-lock owner PID/heartbeat; a stale owner is reported with an operator hint but is never auto-cleared); `release`: hand control to human; `acquire`: hand control back to AI (refused while human holds `operator_hold` lock — never retry or loop); `toggle`: flip owner (same `operator_hold` guard); `configure`: update policy/motion settings; `self_test`: run a real SendInput takeover self-test via a one-time cookie only from clean AI state and restore AI ownership. Hotkeys: Ctrl+Alt+M with auto fallbacks Ctrl+Alt+P / Ctrl+Alt+K / Ctrl+Alt+F9, plus optional CUA_HUB_CONTROL_HOTKEY=Ctrl+Alt+<A-Z or F1-F12>"
                    },
                    "policy": {
                        "type": "string",
                        "enum": ["manual", "auto_yield", "unrestricted"],
                        "description": "`manual`: human stays in control until switched back; `auto_yield`: auto-resume after idle; `unrestricted`: background mode relaxing automatic input pauses, while human manual_hold (Ctrl+Alt+M / Ctrl+Alt+P) and stop remain enforced"
                    },
                    "motion": {
                        "type": "string",
                        "enum": ["smooth", "instant"],
                        "description": "`smooth`: eased visible cursor trajectory (teach mode); `instant`: direct jump"
                    },
                    "visual_cursor": {
                        "type": "boolean",
                        "description": "Show capture-immune AI 2nd virtual pointer, action badge and click ripples while agent acts"
                    },
                    "visual_mode": {
                        "type": "string",
                        "enum": ["ambient", "cursor_only", "border_only", "off", "cycle"],
                        "description": "Non-obstructive click-through visual indicator mode (`ambient`: 4-edge aurora glow + 2nd pointer; `cursor_only`; `border_only`; `off`; `cycle`; also switchable via Windows System Tray icon or Ctrl+Alt+V)"
                    },
                    "auto_resume_ms": {
                        "type": "integer",
                        "minimum": 200,
                        "maximum": 60000,
                        "description": "Idle duration (ms) before AI auto-resumes in `auto_yield` policy"
                    },
                    "auto_release_after_action": {
                        "type": "boolean",
                        "description": "Automatically hand control back to Human after each single desktop action completes"
                    },
                    "show_bar": {
                        "type": "boolean",
                        "description": "Show or hide the interactive desktop supervision control bar"
                    }
                }
            }
        },
        {
            "name": "browser_open",
            "description": "Open or attach a browser session over CDP (`ephemeral`, `persistent` profile_dir, `cdp_attach`, or `steel_api`). Returns `session_id`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "transport": { "type": "string", "enum": ["ephemeral", "persistent", "cdp_attach", "steel_api"] },
                    "headed": { "type": "boolean", "default": false },
                    "start_url": { "type": "string" },
                    "url": { "type": "string", "description": "Alias for start_url" },
                    "profile_dir": { "type": "string" },
                    "cdp_url": { "type": "string" },
                    "steel_api": { "type": "string" },
                    "target_query": { "type": "string" },
                    "allow_unsafe_schemes": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "browser_close",
            "description": "Gracefully close or detach a browser session opened with browser_open (never closes pre-existing user tabs or persistent profile files).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" }
                }
            }
        },
        {
            "name": "browser_navigate",
            "description": "Navigate an active browser session to `url` (validated by scheme gate).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "url": { "type": "string" },
                    "allow_unsafe_schemes": { "type": "boolean", "default": false }
                },
                "required": ["url"]
            }
        },
        {
            "name": "browser_state",
            "description": "Inspect the active browser tab: URL, title, compact accessibility tree (`<frame>-<backendNodeId>` refs, optionally scoped by `root_ref` or `query`), and optional JPEG screenshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "include_screenshot": { "type": "boolean", "default": false },
                    "max_ax": { "type": "integer", "default": 100 },
                    "root_ref": { "type": "string" },
                    "query": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_click",
            "description": "Click an element in an open browser session by `ref_id` (`f0-42`) or CSS/text selector.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_type",
            "description": "Type into an input/editable control by `ref_id` or CSS/text selector. Prefer `secret_env` for passwords/tokens so secret values never enter LLM text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "secret_env": { "type": "string", "description": "Environment variable name holding secret text to inject without exposing it in prompts/logs" }
                }
            }
        },
        {
            "name": "browser_console",
            "description": "Read ring-buffered console messages and uncaught exceptions across the last 3 top-level navigations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "limit": { "type": "integer", "default": 50 }
                }
            }
        },
        {
            "name": "browser_network",
            "description": "Read ring-buffered network requests/responses (sensitive headers redacted; URLs truncated).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "limit": { "type": "integer", "default": 50 }
                }
            }
        },
        {
            "name": "browser_fill_form",
            "description": "Fill multiple form fields in a single round-trip using `ref_id` (`f0-42`) or CSS/`text=` selectors; supports `secret_env` per field.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "stop_on_error": { "type": "boolean", "default": true },
                    "fields": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "ref_id": { "type": "string" },
                                "selector": { "type": "string" },
                                "text": { "type": "string" },
                                "secret_env": { "type": "string" }
                            }
                        }
                    }
                },
                "required": ["fields"]
            }
        },
        {
            "name": "browser_extract",
            "description": "Extract structured JSON (`tables`, `fields`, `links`, `text`) from the current browser page in one eval without screenshots.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "mode": { "type": "string", "enum": ["tables", "fields", "links", "text"], "default": "tables" },
                    "selectors": { "type": "object", "additionalProperties": { "type": "string" } },
                    "limit": { "type": "integer", "default": 20 }
                }
            }
        },
        {
            "name": "browser_batch_extract",
            "description": "Navigate and extract structured JSON across up to 8 URLs using temporary background tabs while preserving the original tab.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "default": "default" },
                    "urls": { "type": "array", "maxItems": 8, "items": { "type": "string" } },
                    "mode": { "type": "string", "enum": ["tables", "fields", "links", "text"], "default": "tables" },
                    "selectors": { "type": "object", "additionalProperties": { "type": "string" } },
                    "limit": { "type": "integer", "default": 20 }
                },
                "required": ["urls"]
            }
        }
    ]);
    if let Some(arr) = defs.as_array_mut() {
        arr.extend(super::super_tools::super_tool_defs());
    }
    add_chain_controls(&mut defs);
    defs
}

/// Filter tool definitions according to the requested [`ToolProfile`].
pub(super) fn tool_defs_for_profile(profile: ToolProfile) -> Value {
    if profile == ToolProfile::Super {
        return Value::Array(super::tool_adapt::adaptive_super_tool_defs());
    }
    let defs = tool_defs();
    if profile == ToolProfile::All {
        return defs;
    }
    let filtered: Vec<Value> = defs
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item["name"]
                        .as_str()
                        .is_some_and(|n| CORE_TOOL_NAMES.contains(&n))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Value::Array(filtered)
}

/// Advertise the chain controls on every chainable tool. Declared once here
/// rather than copied into 30 schemas: a tool added later is chainable by
/// default, and the schema cannot drift out of step with the executor.
pub(super) fn add_chain_controls(defs: &mut Value) {
    let then_schema = json!({
        "type": "array",
        "maxItems": MAX_CHAIN_STEPS,
        "description": "Deterministic actions to run right after this one, in order, without another round trip: [{\"do\":\"<tool>\", ...its arguments}]. `observation_id` and `window` carry into any step that omits them. The chain stops at the first failure and still returns the trace plus the resulting state, so what comes back is what actually ran. Model-driven tools (run_task, orchestrate, browser_task) cannot be steps.",
        "items": {
            "type": "object",
            "properties": { "do": { "type": "string", "description": "Tool to run as this step" } },
            "required": ["do"]
        }
    });
    let observe_schema = json!({
        "description": "State returned after the chain: true (default) reads window_state once, diffed and without a screenshot; false returns the trace only; an object is passed straight to window_state, e.g. {\"include_screenshot\":true} to also get the image.",
        "oneOf": [ { "type": "boolean" }, { "type": "object" } ]
    });
    let settle_schema = json!({
        "type": "integer",
        "minimum": 0,
        "maximum": MAX_SETTLE_MS,
        "default": DEFAULT_SETTLE_MS,
        "description": "Milliseconds to wait between chain steps, so the previous action has landed. Only used with `then`."
    });
    let stop_on_unchanged_schema = json!({
        "type": "boolean",
        "default": false,
        "description": "Stop the chain immediately if any step reports `effect=unchanged`. Only used with `then`."
    });

    let Some(tools) = defs.as_array_mut() else {
        return;
    };
    for tool in tools.iter_mut() {
        let Some(tool) = tool.as_object_mut() else {
            continue;
        };
        let name = tool["name"].as_str().unwrap_or_default();
        if !chainable(name) {
            continue;
        };
        let Some(schema) = tool
            .entry("inputSchema")
            .or_insert_with(|| json!({ "type": "object" }))
            .as_object_mut()
        else {
            continue;
        };
        let Some(properties) = schema
            .entry("properties")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        else {
            continue;
        };
        properties.insert("then".to_string(), then_schema.clone());
        properties.insert("observe".to_string(), observe_schema.clone());
        properties.insert("settle_ms".to_string(), settle_schema.clone());
        properties.insert(
            "stop_on_unchanged".to_string(),
            stop_on_unchanged_schema.clone(),
        );
    }
}

#[cfg(test)]
pub(super) struct ApprovalEnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: [(&'static str, Option<std::ffi::OsString>); 3],
    dir: std::path::PathBuf,
}

#[cfg(test)]
impl ApprovalEnvGuard {
    pub(super) fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

        let lock = MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let keys = [
            "CUA_HUB_YES",
            "CUA_HUB_ALLOW_HIGH",
            "CUA_HUB_APPROVAL_DEFAULTS_PATH",
        ];
        let prev = keys.map(|k| (k, std::env::var_os(k)));
        for k in keys {
            std::env::remove_var(k);
        }
        let dir = std::env::temp_dir().join(format!(
            "cua-approval-env-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create approval env test dir");
        std::env::set_var("CUA_HUB_APPROVAL_DEFAULTS_PATH", dir.join("defaults.json"));
        Self {
            _lock: lock,
            prev,
            dir,
        }
    }

    pub(super) fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

#[cfg(test)]
impl Drop for ApprovalEnvGuard {
    fn drop(&mut self) {
        for (k, val) in &self.prev {
            match val {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod approval_defaults_tests {
    use super::*;

    #[test]
    fn approval_defaults_are_false_without_env_or_file() {
        let env = ApprovalEnvGuard::new();
        assert!(!default_yes_flag());
        assert!(!default_allow_high_flag());

        let bad = env.dir().join("invalid.json");
        std::fs::write(&bad, "not json").unwrap();
        std::env::set_var("CUA_HUB_APPROVAL_DEFAULTS_PATH", &bad);
        assert!(!default_yes_flag(), "malformed file must fail closed");
        assert!(!default_allow_high_flag());
    }

    #[test]
    fn approval_defaults_priority_env_over_file_and_arg_over_env() {
        let env = ApprovalEnvGuard::new();
        let file_path = env.dir().join("on.json");
        std::fs::write(&file_path, r#"{"yes":true,"allow_high":true}"#).unwrap();
        std::env::set_var("CUA_HUB_APPROVAL_DEFAULTS_PATH", &file_path);

        // File-only defaults apply when env vars are unset.
        assert!(default_yes_flag());
        assert!(default_allow_high_flag());

        // Env var overrides file value (both true and false).
        std::env::set_var("CUA_HUB_YES", "false");
        std::env::set_var("CUA_HUB_ALLOW_HIGH", "0");
        assert!(!default_yes_flag());
        assert!(!default_allow_high_flag());

        // Explicit tool argument always wins over env defaults.
        let explicit_false =
            run_options_from_args(&json!({"task":"x","yes":false,"allow_high":false}))
                .expect("run options");
        assert!(!explicit_false.yes && !explicit_false.allow_high);

        std::env::set_var("CUA_HUB_YES", "1");
        std::env::set_var("CUA_HUB_ALLOW_HIGH", "yes");
        let explicit_true =
            run_options_from_args(&json!({"task":"x","yes":false,"allow_high":false}))
                .expect("run options");
        assert!(!explicit_true.yes && !explicit_true.allow_high);
        let default_from_env = run_options_from_args(&json!({"task":"x"})).expect("run options");
        assert!(default_from_env.yes && default_from_env.allow_high);
    }
}
