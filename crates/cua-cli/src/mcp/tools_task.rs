//! Task-lifecycle MCP handlers (`start_task`, `run_task`, `orchestrate`, `browser_task`, `replay_run`).

use serde_json::{json, Value};
use std::path::PathBuf;

use super::protocol::{
    approver_from_elicitor, orchestrate_options_from_args, run_options_from_args, tool_err, tool_ok,
};
use super::tools_desktop::required_str;
use crate::runner;

pub(super) async fn handle_task_tool(name: &str, args: &Value) -> Option<Value> {
    if !matches!(
        name,
        "start_task"
            | "task_status"
            | "task_cancel"
            | "run_task"
            | "orchestrate"
            | "browser_task"
            | "resume_task"
            | "list_runs"
            | "replay_run"
    ) {
        return None;
    }
    Some(dispatch_task_tool(name, args).await)
}

async fn dispatch_task_tool(name: &str, args: &Value) -> Value {
    match name {
        "start_task" => {
            let opts = match run_options_from_args(args) {
                Ok(o) => o,
                Err(e) => return e,
            };
            let id = crate::jobs::start(opts);
            tool_ok(json!({ "job_id": id, "status": "running" }))
        }
        "task_status" => {
            let id = match required_str(args, "job_id") {
                Ok(v) => v,
                Err(e) => return e,
            };
            match crate::jobs::status(&id) {
                Some(value) => tool_ok(value),
                None => tool_err(format!("unknown job: {id}")),
            }
        }
        "task_cancel" => {
            let id = match required_str(args, "job_id") {
                Ok(v) => v,
                Err(e) => return e,
            };
            match crate::jobs::cancel(&id) {
                Some(status) => tool_ok(json!({ "job_id": id, "status": status })),
                None => tool_err(format!("unknown job: {id}")),
            }
        }
        "run_task" => {
            let opts = match run_options_from_args(args) {
                Ok(o) => o,
                Err(e) => return e,
            };
            match runner::run_task(opts).await {
                Ok(report) => {
                    let payload = json!({
                        "summary": report.summary(),
                        "success": report.is_success(),
                        "steps": report.steps,
                        "artifacts": report.run_dir.to_string_lossy(),
                        "ledger": report.ledger,
                    });
                    tool_ok(json!([{ "type": "text", "text": payload.to_string() }]))
                }
                Err(e) => tool_err(e),
            }
        }
        "orchestrate" => {
            let opts = match orchestrate_options_from_args(args) {
                Ok(o) => o,
                Err(e) => return e,
            };
            match crate::orchestrator::run(opts).await {
                Ok(report) => {
                    let payload = json!({
                        "summary": report.summary(),
                        "success": report.success,
                        "steps": report.results.len(),
                        "artifacts": report.run_dir.to_string_lossy(),
                    });
                    tool_ok(json!([{ "type": "text", "text": payload.to_string() }]))
                }
                Err(e) => tool_err(e),
            }
        }
        "browser_task" => {
            let task = match required_str(args, "task") {
                Ok(t) => t,
                Err(e) => return e,
            };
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
            let opts = cua_engine_browser::BrowserRunOptions {
                task,
                max_steps: args["max_steps"].as_u64().unwrap_or(15) as u32,
                dry_run: args["dry_run"].as_bool().unwrap_or(false),
                model: args["model"].as_str().map(str::to_string),
                headed: args["headed"].as_bool().unwrap_or(false),
                start_url: args["start_url"].as_str().map(str::to_string),
                run_dir: None,
                screenshot_quality: 70,
                max_tokens: args["max_tokens"].as_u64().map(|n| n as u32),
                indicate_mouse: args["indicate_mouse"].as_bool(),
                pointer: Some(crate::pointer::pointer_mover()),
                // Same defaults as `run_task`: a caller that lets a model drive a real
                // browser has to say so, or be able to answer a confirmation.
                yes: args["yes"]
                    .as_bool()
                    .unwrap_or_else(super::protocol::default_yes_flag),
                allow_high: args["allow_high"]
                    .as_bool()
                    .unwrap_or_else(super::protocol::default_allow_high_flag),
                approver: approver_from_elicitor(),
                timeout: args["timeout_ms"]
                    .as_u64()
                    .map(std::time::Duration::from_millis),
                cancel: None,
                transport,
                target_query: args["target_query"].as_str().map(str::to_string),
                allow_unsafe_schemes: args["allow_unsafe_schemes"].as_bool().unwrap_or(false),
                system1_model: args["system1_model"].as_str().map(str::to_string),
            };
            match cua_engine_browser::run_task(opts).await {
                Ok(report) => {
                    let payload = json!({
                        "summary": report.outcome.summary(report.steps),
                        "success": report.outcome.is_success(),
                        "steps": report.steps,
                        "token_usage": report.token_usage,
                        "artifacts": report.run_dir.to_string_lossy(),
                        "ledger": report.ledger,
                    });
                    tool_ok(json!([{ "type": "text", "text": payload.to_string() }]))
                }
                Err(e) => tool_err(e),
            }
        }
        "resume_task" => {
            let run_id = match required_str(args, "run_id") {
                Ok(v) => v,
                Err(e) => return e,
            };
            if run_id.contains(['/', '\\', '.']) {
                return tool_err("invalid run_id");
            }
            let pause_file = std::path::Path::new("data/runs")
                .join(&run_id)
                .join("pause.json");
            if pause_file.exists() {
                let _ = std::fs::remove_file(&pause_file);
            }
            let updated = match cua_core::state::global_db() {
                Some(db) => match db.resume_run_status(&run_id) {
                    Ok(n) => n,
                    Err(e) => return tool_err(e),
                },
                None => 0,
            };
            tool_ok(json!({
                "ok": true,
                "run_id": run_id,
                "status": "running",
                "db_rows_updated": updated,
            }))
        }
        "list_runs" => {
            let limit = args["limit"].as_u64().unwrap_or(20) as usize;
            let root = args["root"].as_str().unwrap_or(".runs");
            match crate::replay::list_runs(std::path::Path::new(root), limit) {
                // A top-level array tells tool_ok these are already MCP content blocks.
                Ok(runs) => tool_ok(json!({ "runs": runs })),
                Err(e) => tool_err(e),
            }
        }
        "replay_run" => {
            let dir = match required_str(args, "dir") {
                Ok(d) => d,
                Err(e) => return e,
            };
            let opts = crate::replay::ReplayOptions {
                dir: std::path::PathBuf::from(dir),
                dry_run: args["dry_run"].as_bool().unwrap_or(false),
                yes: args["yes"]
                    .as_bool()
                    .unwrap_or_else(super::protocol::default_yes_flag),
                allow_high: args["allow_high"]
                    .as_bool()
                    .unwrap_or_else(super::protocol::default_allow_high_flag),
                allow_prefixes: cua_core::policy::allow_prefixes_from_env(),
                max_steps: args["max_steps"].as_u64().map(|n| n as u32),
                approver: approver_from_elicitor(),
            };
            match crate::replay::replay(opts).await {
                Ok(report) => tool_ok(json!({
                    "summary": report.summary(),
                    "executed": report.executed,
                    "skipped": report.skipped,
                    "dry_run": report.dry_run,
                })),
                Err(e) => tool_err(e),
            }
        }
        other => tool_err(format!("unknown task tool: {other}")),
    }
}
