//! Sanitized MCP JSONL audit logging.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::Result;
use serde_json::{json, Value};

pub(super) static AUDIT_OVERRIDE_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(super) fn mcp_audit_log_path() -> PathBuf {
    if let Ok(guard) = AUDIT_OVERRIDE_PATH.lock() {
        if let Some(p) = guard.as_ref() {
            return p.clone();
        }
    }
    if let Ok(p) = std::env::var("CUA_MCP_AUDIT_LOG") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from(".runs").join("mcp_audit.jsonl")
}

pub(super) static MCP_AUDIT_MUTEX: Mutex<()> = Mutex::new(());

pub(super) fn sanitize_audit_val(v: &Value) -> Value {
    match v {
        Value::Null => json!({ "type": "null" }),
        Value::Bool(_) => json!({ "type": "bool" }),
        Value::Number(_) => json!({ "type": "number" }),
        Value::String(s) => {
            let len = s.chars().count();
            json!({
                "type": "string",
                "len": len,
                "length": len,
            })
        }
        Value::Array(arr) => json!({
            "type": "array",
            "len": arr.len(),
            "length": arr.len(),
        }),
        Value::Object(map) => json!({
            "type": "object",
            "len": map.len(),
            "length": map.len(),
        }),
    }
}

pub(super) fn sanitize_audit_args(args: &Value) -> Value {
    if let Some(map) = args.as_object() {
        let mut sanitized = serde_json::Map::new();
        for (k, v) in map {
            sanitized.insert(k.clone(), sanitize_audit_val(v));
        }
        Value::Object(sanitized)
    } else if args.is_null() {
        json!({})
    } else {
        sanitize_audit_val(args)
    }
}

pub(super) fn determine_audit_effect(tool: &str, result: &Value) -> String {
    if result["isError"].as_bool().unwrap_or(false) {
        return "failed".to_string();
    }
    // Historical outcomes describe earlier actions, not this query.
    if tool == "list_runs" {
        return "read_only".to_string();
    }
    if let Some(parts) = result["content"].as_array() {
        for part in parts {
            if let Some(text) = part["text"].as_str() {
                if text.contains("effect=changed") {
                    return "changed".to_string();
                }
                if text.contains("effect=unchanged") {
                    return "unchanged".to_string();
                }
                if text.contains("effect=unverifiable") {
                    return "unverifiable".to_string();
                }
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if let Some(e) = parsed["effect"].as_str() {
                        return e.to_string();
                    }
                    if parsed["verified_effect"].as_bool() == Some(true) {
                        return "changed".to_string();
                    }
                }
            }
        }
    }
    if let Some(e) = result.get("effect").and_then(|v| v.as_str()) {
        return e.to_string();
    }
    let read_only_tools = [
        "capture_screen",
        "capture_window",
        "window_state",
        "accessibility_tree",
        "find_control",
        "control_state",
        "screen_info",
        "list_windows",
        "list_apps",
        "clipboard_get",
        "inspect_accessibility",
        "browser_state",
        "browser_extract",
        "browser_batch_extract",
        "browser_console",
        "browser_network",
        "task_status",
        "sense",
        "extract",
    ];
    if read_only_tools.contains(&tool) {
        return "read_only".to_string();
    }
    if tool == "replay_run" {
        return "replayed".to_string();
    }
    "unverifiable".to_string()
}

pub(super) fn record_mcp_audit(tool: &str, args: &Value, result: &Value) {
    if let Err(e) = record_mcp_audit_inner(tool, args, result) {
        tracing::warn!(error = %e, tool = tool, "failed to record MCP audit log");
    }
}

pub(super) fn record_mcp_audit_inner(tool: &str, args: &Value, result: &Value) -> Result<()> {
    let path = mcp_audit_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let is_error = result["isError"].as_bool().unwrap_or(false);
    let mut effect = determine_audit_effect(tool, result);
    if effect == "unverifiable" && tool == "app_fast" {
        if let Some(action) = args["action"].as_str() {
            if matches!(
                action.trim().to_ascii_lowercase().as_str(),
                "list_windows" | "list_apps" | "clipboard_get" | "screen_info"
            ) {
                effect = "read_only".to_string();
            }
        }
    }
    let is_replay = tool == "replay_run"
        || args
            .get("replay")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

    let sanitized_params = sanitize_audit_args(args);
    let entry = serde_json::json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "tool": tool,
        "params": sanitized_params,
        "ok": !is_error,
        "status": if is_error { "failed" } else { "ok" },
        "effect": effect,
        "replay": is_replay,
    });

    let line = cua_core::security::SecretRedactor::redact(&serde_json::to_string(&entry)?);
    let _guard = match MCP_AUDIT_MUTEX.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(file, "{line}")?;
    Ok(())
}
