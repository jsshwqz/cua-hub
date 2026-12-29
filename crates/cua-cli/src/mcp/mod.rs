//! Minimal MCP server: newline-delimited JSON-RPC 2.0 over stdio, plus a
//! streamable-HTTP style POST endpoint (`/mcp`) for remote or containerised
//! clients.

mod audit;
pub(crate) mod chain;
mod dialog_guard;
mod flow;
mod protocol;
mod snapshot_spill;
mod super_tools;
pub(super) mod tool_adapt;
mod tools_browser;
mod tools_desktop;
mod tools_task;

use serde_json::{json, Value};

#[cfg(test)]
pub use chain::notify_external_input;
pub(crate) use protocol::run_options_from_args;
pub use protocol::{handle_request, serve_http_with_profile, serve_with_profile, ToolProfile};

/// Execute an MCP tool directly (used by `browser-ctl` / `desktop-ctl` CLI commands).
pub async fn call_tool_direct(name: &str, args: &Value) -> Value {
    call_tool_single(name, args).await
}

pub(super) async fn call_tool_single(name: &str, args: &Value) -> Value {
    let result = call_tool_single_inner(name, args).await;
    audit::record_mcp_audit(name, args, &result);
    result
}

fn attach_standalone_dialog_note(res: &mut Value, learned: bool, drained: &[Value]) {
    if !learned && drained.is_empty() {
        return;
    }
    let Some(parts) = res.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    let Some(first_text) = parts.first_mut().and_then(|p| p.get_mut("text")) else {
        return;
    };
    let Some(raw) = first_text.as_str() else {
        return;
    };
    if let Ok(mut parsed) = serde_json::from_str::<Value>(raw) {
        if let Some(map) = parsed.as_object_mut() {
            if learned {
                map.insert("dialog_learned".into(), json!(true));
            }
            if !drained.is_empty() {
                map.insert("auto_dialogs".into(), json!(drained));
            }
            *first_text = json!(parsed.to_string());
            return;
        }
    }
    let handled_count = drained
        .iter()
        .filter(|d| d["handled"].as_bool() == Some(true))
        .count();
    let mut suffix = String::new();
    if learned {
        suffix.push_str(" [dialog_learned=true]");
    }
    if handled_count > 0 {
        suffix.push_str(&format!(" [auto_dialogs_handled={handled_count}]"));
    }
    if !suffix.is_empty() {
        *first_text = json!(format!("{raw}{suffix}"));
    }
}

pub(super) async fn call_tool_single_inner(name: &str, args: &Value) -> Value {
    // Single funnel for every executed tool (direct calls, chains, skill(invoke), facades).
    // Boxed to keep the future type finite across skill(invoke) recursion.
    let res = Box::pin(call_tool_single_dispatch(name, args)).await;
    let is_err = res["isError"].as_bool().unwrap_or(false);
    tool_adapt::record_tool_use(name, args, is_err);
    res
}

async fn call_tool_single_dispatch(name: &str, args: &Value) -> Value {
    if let Some(res) = Box::pin(super_tools::handle_super_tool(name, args)).await {
        return res;
    }
    if let Some(res) = tools_task::handle_task_tool(name, args).await {
        return res;
    }
    match name {
        "browser_open"
        | "browser_close"
        | "browser_navigate"
        | "browser_state"
        | "browser_click"
        | "browser_type"
        | "browser_fill_form"
        | "browser_extract"
        | "browser_batch_extract"
        | "browser_console"
        | "browser_network" => tools_browser::handle_browser_session_tool(name, args).await,
        _ => {
            let guard_standalone = !dialog_guard::is_in_dialog_guard()
                && !dialog_guard::is_in_flow_exec()
                && matches!(
                    name,
                    "key" | "click" | "invoke_element" | "invoke_control" | "window_input"
                );
            let win_hint = if guard_standalone {
                dialog_guard::window_hint_from_args(args)
            } else {
                None
            };
            let pre_dialog = if guard_standalone {
                let resolved_win = win_hint
                    .as_ref()
                    .and_then(|w| tools_desktop::resolve_window_arg(w).ok());
                dialog_guard::capture_pre_action_dialog(name, args, resolved_win.as_ref())
            } else {
                None
            };

            let mut res = tools_desktop::handle_desktop_tool(name, args).await;

            if guard_standalone && !res["isError"].as_bool().unwrap_or(false) {
                let resolved_win = win_hint
                    .as_ref()
                    .and_then(|w| tools_desktop::resolve_window_arg(w).ok());
                let learned = if let Some((ref summary, ref action)) = pre_dialog {
                    dialog_guard::learn_if_dialog_dismissed(
                        summary,
                        action.clone(),
                        resolved_win.as_ref(),
                    )
                    .await
                } else {
                    false
                };
                let wait_ms = if learned { 90 } else { 60 };
                let drained = dialog_guard::drain_matching_dialogs(
                    win_hint.as_ref(),
                    &[],
                    true,
                    true,
                    true,
                    wait_ms,
                    dialog_guard::MAX_CONSECUTIVE_AUTO_DIALOGS,
                )
                .await;
                attach_standalone_dialog_note(&mut res, learned, &drained);
            }
            res
        }
    }
}

#[cfg(test)]
mod tests {
    use super::audit::*;
    use super::chain::*;
    use super::protocol::*;
    use super::tools_browser::*;
    use super::tools_desktop::*;
    use super::*;
    use crate::observations;
    use cua_core::Effect;
    use serde_json::{json, Value};

    fn window(x: i32, y: i32, width: u32, height: u32) -> cua_io::WindowInfo {
        cua_io::WindowInfo {
            id: 42,
            pid: 7,
            app: "probe".into(),
            title: "cua-probe".into(),
            x,
            y,
            width,
            height,
            minimized: false,
            focused: true,
        }
    }

    #[test]
    fn a_window_relative_point_stays_inside_the_window() {
        let win = window(100, 200, 400, 300);
        // Inside, including the first pixel of each edge.
        assert_eq!(
            window_relative_point(&win, Some(0), Some(0)).unwrap(),
            Some((100, 200))
        );
        assert_eq!(
            window_relative_point(&win, Some(399), Some(299)).unwrap(),
            Some((499, 499))
        );
        // No point at all is the documented "just type into the focused window".
        assert_eq!(window_relative_point(&win, None, None).unwrap(), None);
    }

    #[test]
    fn an_offset_that_would_escape_the_window_is_refused() {
        let win = window(100, 200, 400, 300);
        for (x, y) in [(400, 0), (0, 300), (-1, 10), (10, -1), (5000, 5000)] {
            let refused = window_relative_point(&win, Some(x), Some(y)).unwrap_err();
            assert_eq!(refused["isError"], true, "({x},{y}) must not be clicked");
            let text = refused["content"][0]["text"].as_str().unwrap_or_default();
            assert!(
                text.contains("offset_outside_window"),
                "the caller needs the code, not a prose apology: {text}"
            );
        }
    }

    #[test]
    fn the_refusal_names_the_window_it_compared_against() {
        let win = window(100, 200, 400, 300);
        let text = window_relative_point(&win, Some(900), Some(10)).unwrap_err()["content"][0]
            ["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(text.contains("(900,10)"), "say which offset: {text}");
        assert!(text.contains("400x300"), "say against what: {text}");
        assert!(text.contains("cua-probe"), "say which window: {text}");
    }

    #[test]
    fn half_a_point_is_not_a_click() {
        // Before the fix, x alone was silently ignored and the text still went out
        // under an answer that read like the aiming had happened.
        let win = window(0, 0, 100, 100);
        for pair in [(Some(5), None), (None, Some(5))] {
            let refused = window_relative_point(&win, pair.0, pair.1).unwrap_err();
            let text = refused["content"][0]["text"].as_str().unwrap_or_default();
            assert!(text.contains("half_a_point"), "{text}");
        }
    }

    #[test]
    fn a_huge_offset_cannot_wrap_through_i32() {
        // `as i32` would fold 2^32+50 back to 50 -- inside the window -- after the
        // check above, which is the shape of the escape this test pins closed.
        let win = window(0, 0, 100, 100);
        assert!(window_relative_point(&win, Some(1 << 32), Some(1 << 32)).is_err());
        // A window sitting against the far edge of the coordinate space cannot
        // produce an absolute point the input layer can address.
        let far = window(i32::MAX - 50, 0, 400, 400);
        let refused = window_relative_point(&far, Some(300), Some(10)).unwrap_err();
        let text = refused["content"][0]["text"].as_str().unwrap_or_default();
        assert!(text.contains("outside the coordinate range"), "{text}");
    }

    #[test]
    fn a_degenerate_control_rectangle_has_no_centre() {
        // (0,0,0,0) is what a toolkit answers for a control it never laid out. Its
        // "centre" is the top-left pixel of the screen, and invoke_control used to
        // click exactly there.
        assert_eq!(control_center((0, 0, 0, 0)), None);
        assert_eq!(control_center((12, 8, 0, 40)), None);
        assert_eq!(control_center((12, 8, 40, -3)), None);
        assert_eq!(control_center((10, 10, 20, 8)), Some((20, 14)));
    }

    #[test]
    fn an_unauthenticated_remote_bind_says_so_out_loud() {
        let token: Option<String> = None;
        let notice = unauthenticated_remote_notice("0.0.0.0:8765", false, &token)
            .expect("a remote bind without a token must warn");
        assert!(notice.contains("NO authentication"), "{notice}");
        assert!(notice.contains("0.0.0.0:8765"), "name the port at risk");
        assert!(notice.contains("CUA_HUB_MCP_TOKEN"), "and the way out");
    }

    #[test]
    fn a_local_or_token_protected_bind_is_not_warned_about() {
        // Flooding a false warning onto every normal start would train the operator
        // to scroll past the one that matters.
        let token: Option<String> = None;
        assert!(unauthenticated_remote_notice("127.0.0.1:8765", true, &token).is_none());
        let guarded = Some("secret".to_string());
        assert!(unauthenticated_remote_notice("0.0.0.0:8765", false, &guarded).is_none());
    }

    #[test]
    fn responses_carry_envelope() {
        let r = success_response(json!(7), json!({"ok": true}));
        assert_eq!(r["jsonrpc"], "2.0");
        assert_eq!(r["id"], 7);
        assert_eq!(r["result"]["ok"], true);
    }

    #[test]
    fn tool_errors_are_results_not_protocol_errors() {
        let e = tool_err("boom");
        assert_eq!(e["isError"], true);
        assert_eq!(e["content"][0]["type"], "text");
    }

    fn test_window(id: u32, app: &str, title: &str) -> cua_io::WindowInfo {
        cua_io::WindowInfo {
            id,
            pid: id,
            app: app.to_string(),
            title: title.to_string(),
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            minimized: false,
            focused: false,
        }
    }

    #[test]
    fn window_selector_requires_one_match() {
        let windows = vec![
            test_window(1, "FreeCAD", "* Unnamed - FreeCAD"),
            test_window(2, "FreeCAD", "gui_block - FreeCAD"),
            test_window(3, "Notepad", "Untitled"),
        ];

        assert!(matches!(pick_window(&windows, "Untitled"), WindowPick::One(w) if w.id == 3));
        assert!(matches!(pick_window(&windows, "gui_block"), WindowPick::One(w) if w.id == 2));
        assert!(matches!(
            pick_window(&windows, "FreeCAD"),
            WindowPick::Many(_)
        ));
        assert!(matches!(pick_window(&windows, "chrome"), WindowPick::None));
    }

    #[test]
    fn window_arg_accepts_id_forms() {
        assert_eq!(window_arg_id(&json!(42)), Some(42));
        assert_eq!(window_arg_id(&json!("42")), Some(42));
        assert_eq!(window_arg_id(&json!({"id": "42"})), Some(42));
        assert_eq!(window_arg_id(&json!({"id": 42})), Some(42));
        assert_eq!(window_arg_id(&json!({"app": "FreeCAD"})), None);
    }

    #[tokio::test]
    async fn initialize_returns_server_info() {
        let req = json!({"jsonrpc": "2.0", "id": 9, "method": "initialize", "params": {}});
        let resp = handle_request(req).await.unwrap();
        assert_eq!(resp["id"], 9);
        assert_eq!(resp["result"]["serverInfo"]["name"], "cua-hub");
    }

    #[tokio::test]
    async fn notifications_get_no_response() {
        let req = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert!(handle_request(req).await.is_none());
    }

    #[test]
    fn tool_list_includes_run_task_and_capture() {
        let names: Vec<String> = tool_defs()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"run_task".to_string()));
        assert!(names.contains(&"orchestrate".to_string()));
        assert!(names.contains(&"browser_task".to_string()));
        assert!(names.contains(&"capture_screen".to_string()));
        assert!(names.contains(&"list_windows".to_string()));
        assert!(names.contains(&"capture_window".to_string()));
        assert!(names.contains(&"window_state".to_string()));
        assert!(names.contains(&"wait_for_change".to_string()));
        assert!(names.contains(&"focus_window".to_string()));
        assert!(names.contains(&"window_input".to_string()));
        assert!(names.contains(&"invoke_element".to_string()));
        assert!(names.contains(&"set_element_value".to_string()));
        assert!(names.contains(&"list_runs".to_string()));
        assert!(names.contains(&"replay_run".to_string()));
        assert!(names.contains(&"type_text".to_string()));
        assert!(names.contains(&"scroll".to_string()));
        assert!(names.contains(&"drag".to_string()));
        assert!(names.contains(&"clipboard_get".to_string()));
        assert!(names.contains(&"mouse_down".to_string()));
        assert!(names.contains(&"screen_info".to_string()));
        assert!(names.contains(&"set_control_text".to_string()));
        assert!(names.contains(&"control_state".to_string()));
        assert!(names.contains(&"start_task".to_string()));
        assert!(names.contains(&"task_status".to_string()));
        assert!(names.contains(&"invoke_control".to_string()));
    }

    #[test]
    fn tool_list_includes_app_and_secondary_action_tools() {
        let names: Vec<String> = tool_defs()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"list_apps".to_string()));
        assert!(names.contains(&"launch_app".to_string()));
        assert!(names.contains(&"perform_secondary_action".to_string()));
    }

    #[test]
    fn find_control_and_control_state_schemas_expose_traversal_budget_limits() {
        let tools = tool_defs();
        let find_ctrl = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "find_control")
            .expect("find_control defined");
        let props = &find_ctrl["inputSchema"]["properties"];
        assert!(props.get("max_nodes").is_some());
        assert!(props.get("max_depth").is_some());

        let ctrl_state = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "control_state")
            .expect("control_state defined");
        let props = &ctrl_state["inputSchema"]["properties"];
        assert!(props.get("max_nodes").is_some());
        assert!(props.get("max_depth").is_some());
    }

    #[test]
    fn action_limits_parses_explicit_and_default_budgets() {
        // Defaults when arguments are omitted:
        let (nodes, depth) = action_limits(&json!({}));
        assert_eq!(nodes, cua_engine_access::DEFAULT_ACTION_NODES);
        assert_eq!(depth, cua_engine_access::DEFAULT_ACTION_DEPTH);

        // Explicit values clamped within bounds:
        let (nodes, depth) = action_limits(&json!({
            "max_nodes": 1500,
            "max_depth": 14
        }));
        assert_eq!(nodes, 1500);
        assert_eq!(depth, 14);

        // Clamping lower and upper bounds:
        let (nodes, depth) = action_limits(&json!({
            "max_nodes": 0,
            "max_depth": 0
        }));
        assert_eq!(nodes, 1);
        assert_eq!(depth, 1);

        let (nodes, depth) = action_limits(&json!({
            "max_nodes": 200_000,
            "max_depth": 100
        }));
        assert_eq!(nodes, 100_000);
        assert_eq!(depth, 64);
    }

    #[test]
    fn a_popup_already_shown_in_the_tree_is_not_read_twice() {
        // The UIA node for an open menu, and the popup HWNDs for the same menu
        // plus its shadow.
        let shown = [(863, 210, 183, 54), (730, 148, 808, 729)];
        assert!(covered_by(&shown, (863, 210, 183, 54)), "identical rect");
        assert!(
            covered_by(&shown, (863, 210, 188, 59)),
            "menu with its shadow border"
        );
        assert!(
            !covered_by(&shown, (40, 40, 300, 200)),
            "an unrelated window"
        );
        assert!(covered_by(&shown, (0, 0, 0, 0)), "an empty rect");
    }

    #[test]
    fn window_state_exposes_diff_control() {
        let defs = tool_defs();
        let def = defs
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "window_state")
            .expect("window_state should be declared");
        assert!(def["inputSchema"]["properties"]["disable_diffing"].is_object());
        assert!(def["description"]
            .as_str()
            .expect("description")
            .contains("baseline_reset"));
    }

    #[test]
    fn every_tool_is_described_with_an_object_schema() {
        for tool in tool_defs().as_array().unwrap() {
            let name = tool["name"].as_str().unwrap_or("<unnamed>");
            assert!(
                tool["description"].as_str().is_some_and(|d| d.len() > 20),
                "{name} needs a description a model can act on"
            );
            assert_eq!(tool["inputSchema"]["type"], "object", "{name} schema");
        }
    }

    fn first_json_text(result: &Value) -> Value {
        let text = result["content"][0]["text"].as_str().expect("a text block");
        serde_json::from_str(text).expect("the chain summary should be JSON")
    }

    #[test]
    fn chain_controls_are_advertised_on_primitives_only() {
        for tool in tool_defs().as_array().unwrap() {
            let name = tool["name"].as_str().unwrap_or("<unnamed>");
            let has_then = tool["inputSchema"]["properties"]["then"].is_object();
            assert_eq!(
                has_then,
                chainable(name),
                "{name} should advertise `then` exactly when it can chain"
            );
        }
        assert!(!chainable("run_task"));
        assert!(chainable("click"));
    }

    #[tokio::test]
    async fn initialize_tells_the_caller_chains_exist() {
        let response = handle_request(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize"
        }))
        .await
        .expect("initialize gets a response");
        let instructions = response["result"]["instructions"].as_str().unwrap();
        assert!(
            instructions.contains("then:"),
            "the server should state that actions can be chained"
        );
    }

    #[tokio::test]
    async fn chain_validates_the_whole_sequence_before_running_anything() {
        // The head would fail anyway, but the point is that the answer names the
        // bad step: an invalid step seven must not perform actions one to six.
        let result = call_tool(
            "invoke_control",
            &json!({ "then": [{ "do": "run_task", "task": "x" }] }),
        )
        .await;
        assert_eq!(result["isError"], true);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("step 0") && text.contains("run_task"),
            "should blame the step, got {text}"
        );
        assert!(
            !text.contains("no control"),
            "the head must not have run, got {text}"
        );
    }

    #[tokio::test]
    async fn chain_rejects_a_nested_then_instead_of_nesting() {
        let result = call_tool(
            "invoke_control",
            &json!({ "then": [{ "do": "invoke_control", "then": [] }] }),
        )
        .await;
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("flat"));
    }

    #[tokio::test]
    async fn chain_stops_at_the_first_failing_action() {
        let _guard = TEST_GLOBAL_LOCK.lock().await;
        reset_concurrency_state();
        // `type_text` without text fails before touching the keyboard, so this
        // asserts the stop behaviour without driving the machine.
        let result = call_tool(
            "type_text",
            &json!({
                "observe": false,
                "then": [{ "do": "key", "combo": "Return" }]
            }),
        )
        .await;
        assert_eq!(result["isError"], true);
        let summary = first_json_text(&result);
        assert_eq!(summary["ok"], false);
        assert_eq!(summary["ran"], 1);
        assert_eq!(summary["planned"], 2);
        assert_eq!(summary["stopped_at"], 0);
        assert_eq!(summary["chain"].as_array().unwrap().len(), 1);
        assert!(summary["error"]
            .as_str()
            .unwrap()
            .contains("missing string argument"));
    }

    #[tokio::test]
    async fn chain_step_limit_is_enforced() {
        let steps: Vec<Value> = (0..MAX_CHAIN_STEPS + 1)
            .map(|_| json!({ "do": "key", "combo": "Return" }))
            .collect();
        let result = call_tool("key", &json!({ "then": steps })).await;
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("at most"));
    }

    #[test]
    fn chain_observation_follows_the_last_window_named() {
        let observed = observations::record(observations::Observation {
            id: observations::next_id(),
            window_id: 9_999,
            hash: None,
            shots: Vec::new(),
            nodes: Vec::new(),
            node_windows: Vec::new(),
        });
        let head = json!({ "observation_id": observed });
        let last = json!({ "window": 4321u32 });
        assert_eq!(
            chain_window(vec![head, json!({ "window": 7u32 }), last]),
            Some(4321),
            "a step that names its own window decides where to look next"
        );
        assert_eq!(
            chain_window(vec![json!({}), json!({ "observation_id": observed })]),
            Some(9_999),
            "otherwise the observed window is the one to re-read"
        );
        assert_eq!(chain_window(vec![json!({})]), None);
    }

    #[test]
    fn typed_effect_judges_the_field_not_the_send() {
        assert_eq!(
            typed_effect(Some("abc"), Some("abc")),
            Effect::Unchanged,
            "the report would have said 3 chars typed; the field says otherwise"
        );
        assert_eq!(typed_effect(Some("abc"), Some("abcd")), Effect::Changed);
        // An empty field before and a non-empty one after is still a change.
        assert_eq!(typed_effect(Some(""), Some("x")), Effect::Changed);
        assert_eq!(
            typed_effect(None, Some("x")),
            Effect::Unverifiable,
            "no prior read means no basis to claim either way"
        );
        assert_eq!(typed_effect(Some("x"), None), Effect::Unverifiable);
        assert_eq!(typed_effect(None, None), Effect::Unverifiable);
    }

    #[test]
    fn type_note_shows_the_effect_word_the_audit_parses() {
        let long = "0123456789".repeat(6); // 60 chars, only the last 24 may be echoed.
        let changed = type_note(12, Effect::Changed, Some(&long));
        assert!(changed.contains("typed 12 chars"), "{changed}");
        assert!(changed.contains("effect=changed"), "{changed}");
        assert!(
            changed.contains('…'),
            "long values must be clipped: {changed}"
        );
        assert!(
            !changed.contains("0123456789012345678901"),
            "the head of a long value must not be echoed: {changed}"
        );
        assert!(
            changed.contains(&long[long.len() - 24..]),
            "the tail is the part worth reading: {changed}"
        );

        let short = type_note(3, Effect::Changed, Some("abc"));
        assert_eq!(
            short, "typed 3 chars; effect=changed (field now reads abc)",
            "a value that fits must be shown whole, without an ellipsis"
        );

        let missed = type_note(334, Effect::Unchanged, None);
        assert!(missed.contains("effect=unchanged"), "{missed}");
        assert!(
            missed.contains("still reads exactly as before"),
            "{missed} must not read like a success"
        );

        let blind = type_note(5, Effect::Unverifiable, None);
        assert!(blind.contains("effect=unverifiable"), "{blind}");
    }

    #[test]
    fn step_record_counts_images_without_returning_them() {
        let record = step_record(
            "window_state",
            &json!({
                "content": [
                    { "type": "image", "data": "AAAA", "mimeType": "image/jpeg" },
                    { "type": "text", "text": "the tree" }
                ],
                "isError": false
            }),
        );
        assert_eq!(record["do"], "window_state");
        assert_eq!(record["ok"], true);
        assert_eq!(record["detail"], "the tree");
        assert_eq!(record["images_dropped"], 1);
        assert!(serde_json::to_string(&record).unwrap().len() < 200);
    }

    #[test]
    fn model_driven_entry_points_default_to_asking() {
        // Both of these let a model choose the command, so silence cannot mean
        // consent: a caller has to pass `yes`, or be able to answer a prompt.
        // Isolate ambient approval-default env vars and config files.
        let _approval_env = super::protocol::ApprovalEnvGuard::new();
        let run = run_options_from_args(&json!({ "task": "x" })).expect("run options");
        assert!(!run.yes, "run_task must not default to auto-yes");
        assert!(!run.allow_high);
        let orchestrated =
            orchestrate_options_from_args(&json!({ "task": "x" })).expect("orchestrate options");
        assert!(
            !orchestrated.yes,
            "orchestrate must not default to auto-yes"
        );
        assert!(!orchestrated.allow_high);
    }

    #[test]
    fn consent_is_honoured_when_it_is_given() {
        let run = run_options_from_args(&json!({ "task": "x", "yes": true, "allow_high": true }))
            .expect("run options");
        assert!(run.yes);
        assert!(run.allow_high);
        let orchestrated = orchestrate_options_from_args(&json!({ "task": "x", "yes": true }))
            .expect("orchestrate options");
        assert!(orchestrated.yes);
    }

    fn sample_ui_node(index: usize, control_type: &str, name: &str) -> cua_engine_access::UiNode {
        cua_engine_access::UiNode {
            index,
            depth: 0,
            control_type: control_type.into(),
            name: name.into(),
            automation_id: String::new(),
            rect: (10, 20, 80, 30),
            signature: format!("/{index}:{control_type}"),
            value: String::new(),
            actions: Vec::new(),
            focused: false,
            selected: false,
            checked: None,
        }
    }

    #[test]
    fn accessibility_null_retries_once_and_recovers_or_degrades_to_coordinate_only() {
        let mut attempts = 0usize;
        let mut recovered = 0usize;
        let recovered_attempt = snapshot_with_retry(
            || {
                attempts += 1;
                if attempts == 1 {
                    Ok(cua_engine_access::UiSnapshot {
                        nodes: Vec::new(),
                        truncated: false,
                        unreadable: Vec::new(),
                    })
                } else {
                    Ok(cua_engine_access::UiSnapshot {
                        nodes: vec![sample_ui_node(0, "Window", "Quiz")],
                        truncated: false,
                        unreadable: Vec::new(),
                    })
                }
            },
            || {
                recovered += 1;
            },
        );
        assert_eq!(
            attempts, 2,
            "must retry once when initial snapshot is empty"
        );
        assert_eq!(
            recovered, 1,
            "must invoke client rebuild/refocus before retry"
        );
        match recovered_attempt {
            SnapshotAttempt::Available { snapshot, retried } => {
                assert!(retried);
                assert_eq!(snapshot.nodes.len(), 1);
            }
            other => panic!("expected recovered snapshot, got {other:?}"),
        }

        let mut fail_attempts = 0usize;
        let mut fail_recovered = 0usize;
        let degraded = snapshot_with_retry(
            || {
                fail_attempts += 1;
                Err(cua_core::Error::Capture("UIA root unavailable".into()))
            },
            || {
                fail_recovered += 1;
            },
        );
        assert_eq!(fail_attempts, 2);
        assert_eq!(fail_recovered, 1);
        match degraded {
            SnapshotAttempt::CoordinateOnly {
                retried,
                reason,
                unreadable,
            } => {
                assert!(retried);
                let payload = coordinate_only_accessibility(retried, &reason, &unreadable);
                assert!(
                    !payload.is_null(),
                    "accessibility must never be silent null"
                );
                assert_eq!(payload["mode"], "coordinate-only");
                assert_eq!(payload["available"], false);
                assert_eq!(payload["retried"], true);
                assert!(payload["notice"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("coordinate-only"));
                // An Err-path degradation carries no ledger (there was no
                // snapshot to keep one from).
                assert!(payload.get("unreadable").is_none());
            }
            other => panic!("expected coordinate-only fallback, got {other:?}"),
        }
    }

    /// Batch #54: a 0-node snapshot from a frozen window still carries a
    /// ledger — the degradation must keep it, exactly like accessibility_tree
    /// does, so window_state never says "tree unavailable" while hiding what
    /// went unread.
    #[test]
    fn degraded_coordinate_only_keeps_the_unreadable_ledger() {
        let ledger = vec![cua_engine_access::Unreadable {
            bus: ":1.3".into(),
            path: "/org/a11y/atspi/accessible/root".into(),
            reason: "no reply within 1200ms".into(),
        }];
        let mut attempts = 0usize;
        let degraded = snapshot_with_retry(
            || {
                attempts += 1;
                Ok(cua_engine_access::UiSnapshot {
                    nodes: Vec::new(),
                    truncated: false,
                    unreadable: ledger.clone(),
                })
            },
            || {},
        );
        match degraded {
            SnapshotAttempt::CoordinateOnly {
                retried,
                reason,
                unreadable,
            } => {
                assert!(retried);
                assert!(
                    reason.contains("retry also returned 0 nodes"),
                    "reason: {reason}"
                );
                assert_eq!(unreadable.len(), 1, "ledger must survive degradation");
                assert_eq!(unreadable[0].path, "/org/a11y/atspi/accessible/root");
                let payload = coordinate_only_accessibility(retried, &reason, &unreadable);
                assert_eq!(payload["unreadable"][0]["bus"], ":1.3");
                assert_eq!(
                    payload["unreadable"][0]["path"],
                    "/org/a11y/atspi/accessible/root"
                );
            }
            other => panic!("expected coordinate-only degradation, got {other:?}"),
        }
        assert_eq!(attempts, 2, "both attempts saw the frozen window");
    }

    #[test]
    fn related_windows_default_to_titles_only_until_include_related_is_true() {
        let defs = tool_defs();
        let def = defs
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "window_state")
            .expect("window_state tool");
        assert_eq!(
            def["inputSchema"]["properties"]["include_related"]["default"],
            json!(false)
        );
        assert_eq!(
            def["inputSchema"]["properties"]["include_text"]["default"],
            json!(true)
        );

        let related = vec![
            test_window(91, "browser", "Confirm Submission"),
            test_window(92, "browser", "Helper Tooltip"),
        ];
        let titles = related_title_summaries(&related);
        assert_eq!(
            titles,
            vec![
                json!({ "id": 91, "title": "Confirm Submission" }),
                json!({ "id": 92, "title": "Helper Tooltip" }),
            ]
        );
        let tree_with_titles =
            append_related_titles_only("[0] Window \"Quiz\"\n".to_string(), &related);
        assert!(tree_with_titles.contains("# related window 91 \"Confirm Submission\"\n"));
        assert!(tree_with_titles.contains("# related window 92 \"Helper Tooltip\"\n"));
        assert!(!tree_with_titles.contains("[1]"));
    }

    #[test]
    fn verification_crop_only_fires_on_unverifiable_and_crops_target_neighborhood() {
        let mut node = sample_ui_node(12, "RadioButton", "Option C");
        node.rect = (200, 300, 80, 30);

        // Default (`verify_crop: false`) never pays the fullscreen screenshot tax.
        assert!(!should_capture_verification_crop(
            cua_engine_access::Effect::Unverifiable,
            false
        ));
        assert!(!should_capture_verification_crop(
            cua_engine_access::Effect::Changed,
            true
        ));
        assert!(!should_capture_verification_crop(
            cua_engine_access::Effect::Unchanged,
            true
        ));
        assert!(should_capture_verification_crop(
            cua_engine_access::Effect::Unverifiable,
            true
        ));

        // WindowWitness detects child popup open/close and foreground switches in O(1).
        let base = WindowWitness {
            foreground_id: Some(100),
            related_ids: vec![101],
        };
        assert!(!window_witness_changed(&base, &base));
        assert!(window_witness_changed(
            &base,
            &WindowWitness {
                foreground_id: Some(100),
                related_ids: vec![101, 202],
            }
        ));
        assert!(window_witness_changed(
            &base,
            &WindowWitness {
                foreground_id: Some(300),
                related_ids: vec![101],
            }
        ));

        // Screen is 1920x1080; target is (200, 300, 80, 30).
        // Crop must be a small bounded box around the target, never the full 1920x1080 screen.
        let (cx, cy, cw, ch) =
            compute_target_crop_bounds((0, 0), (1920, 1080), node.rect, TARGET_CROP_MARGIN_PX)
                .expect("valid crop bounds");
        assert!(cw <= 400 && ch <= 400);
        assert!(cw < 1920 && ch < 1080);
        assert!(cx <= 200 && cy <= 300);
        assert!(cx + cw >= 280 && cy + ch >= 330);

        // Verify RGBA sub-region extraction + PNG encoding produces a valid small PNG.
        let full_w = 100u32;
        let full_h = 100u32;
        let raw = vec![128u8; (full_w * full_h * 4) as usize];
        let cropped =
            crop_rgba_region(&raw, full_w, full_h, (10, 20, 24, 16)).expect("valid rgba crop");
        assert_eq!(cropped.len(), (24 * 16 * 4) as usize);
        let png = encode_rgba_png(24, 16, &cropped);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn external_input_pauses_chain_with_step_number_and_resumes_from_last_verified_effect() {
        // This test reads/writes the shared takeover epoch, last-agent cursor and
        // external-input map; hold the global test lock for the whole body so a
        // concurrent chain test cannot preempt step 0 or leave a stale event.
        let _guard = TEST_GLOBAL_LOCK.blocking_lock();
        reset_concurrency_state();
        let rt = tokio::runtime::Runtime::new().unwrap();

        // Build a 3-step chain:
        // - Step 0 (head): verified effect (`verified_effect: true`)
        // - Step 1 (`then[0]`): unverified effect (`verified_effect: false`)
        // - Step 2 (`then[1]`): external mouse/keyboard input detected before step 2 runs!
        //
        // When external input occurs before Step 2:
        // 1. Chain must pause immediately and report `stopped_at: 2`, `last_verified_step: 0`.
        // 2. When resumed via `resume_chain`, it must take a fresh observation (`fresh_observation_id`)
        //    and resume from step 1 (`last_verified_step + 1`), NOT blindly from step 2 (`stopped_at`)!
        notify_external_input(2, "user moved mouse during chain");

        let stale_obs = observations::record(observations::Observation {
            id: observations::next_id(),
            window_id: 77,
            hash: None,
            shots: Vec::new(),
            nodes: Vec::new(),
            node_windows: Vec::new(),
        });
        let paused_response = rt.block_on(call_tool_with(
            "click",
            &json!({
                "x": 100,
                "y": 100,
                "verified_effect": true,
                "settle_ms": 0,
                "observe": false,
                "then": [
                    {
                        "do": "click",
                        "x": 200,
                        "y": 200,
                        "verified_effect": false
                    },
                    {
                        "do": "click",
                        "x": 300,
                        "y": 300,
                        "verified_effect": true
                    }
                ]
            }),
            |_tool, _args| async { tool_ok(json!({ "ok": true })) },
        ));

        assert_eq!(paused_response["isError"], json!(true));
        let paused_summary: Value =
            serde_json::from_str(paused_response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(paused_summary["ok"], json!(false));
        assert_eq!(paused_summary["paused"], json!(true));
        assert_eq!(
            paused_summary["pause_reason"],
            json!("external_input_detected")
        );
        assert_eq!(paused_summary["stopped_at"], json!(2));
        assert_eq!(paused_summary["last_verified_step"], json!(0));
        assert_eq!(paused_summary["resume_from_step"], json!(1));
        assert_eq!(paused_summary["ran"], json!(2));
        assert_eq!(paused_summary["planned"], json!(3));

        let resume_token = paused_summary["resume_token"]
            .as_str()
            .expect("resume_token must be returned")
            .to_string();

        // Resume the paused chain with fresh nodes for the new observation.
        let mut fresh_node = sample_ui_node(0, "RadioButton", "Option A");
        fresh_node.signature = "/0:RadioButton#opt-a".into();
        let resumed_response = rt.block_on(call_tool_with(
            "resume_chain",
            &json!({
                "resume_token": resume_token,
                "fresh_nodes": [fresh_node]
            }),
            |_tool, _args| async { tool_ok(json!({ "ok": true })) },
        ));

        assert_eq!(resumed_response["isError"], json!(false));
        let resumed_summary: Value =
            serde_json::from_str(resumed_response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(resumed_summary["ok"], json!(true));
        assert_eq!(resumed_summary["resumed"], json!(true));
        assert_eq!(
            resumed_summary["resumed_from_step"],
            json!(1),
            "must resume from last_verified_step + 1 (step 1), never blindly from stopped_at (step 2)"
        );
        assert_eq!(resumed_summary["previous_stopped_at"], json!(2));
        let fresh_obs_id = resumed_summary["fresh_observation_id"]
            .as_str()
            .expect("fresh_observation_id must be minted on resume");
        assert_ne!(
            fresh_obs_id, stale_obs,
            "resume must create a brand-new observation instead of reusing the stale one"
        );
        // Steps 1 and 2 must both have run during the resume.
        let chain = resumed_summary["chain"].as_array().unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0]["step"], json!(1));
        assert_eq!(chain[1]["step"], json!(2));
        reset_concurrency_state();
    }

    #[test]
    fn pre_action_foreground_check_refocuses_and_reresolves_when_window_lost_focus() {
        let mut stale_node = sample_ui_node(5, "RadioButton", "A. Ownership");
        stale_node.signature = "/0:Group/1:RadioButton#opt-a".into();
        stale_node.rect = (100, 100, 80, 24);

        // Case 1: Window is already in the foreground -> no refocus or re-parse needed.
        let mut focus_calls = 0usize;
        let mut snap_calls = 0usize;
        let already_fg = ensure_foreground_and_reresolve_with(
            42,
            &stale_node,
            |_| true,
            |_| {
                focus_calls += 1;
                Ok(())
            },
            |_| {
                snap_calls += 1;
                Ok(cua_engine_access::UiSnapshot {
                    nodes: Vec::new(),
                    truncated: false,
                    unreadable: Vec::new(),
                })
            },
        )
        .expect("foreground window succeeds");
        assert!(already_fg.was_foreground);
        assert!(!already_fg.refocused);
        assert!(!already_fg.reresolved);
        assert_eq!(focus_calls, 0);
        assert_eq!(snap_calls, 0);

        // Case 2: Window lost foreground status -> must refocus AND re-resolve target node
        // from a fresh snapshot (picking up its new moved rectangle).
        let mut moved_node = stale_node.clone();
        moved_node.index = 99;
        moved_node.rect = (340, 520, 80, 24);

        let recovered = ensure_foreground_and_reresolve_with(
            42,
            &stale_node,
            |_| false,
            |win_id| {
                assert_eq!(win_id, 42);
                focus_calls += 1;
                Ok(())
            },
            |win_id| {
                assert_eq!(win_id, 42);
                snap_calls += 1;
                Ok(cua_engine_access::UiSnapshot {
                    nodes: vec![sample_ui_node(0, "Window", "Quiz"), moved_node.clone()],
                    truncated: false,
                    unreadable: Vec::new(),
                })
            },
        )
        .expect("refocused and reresolved");
        assert!(!recovered.was_foreground);
        assert!(recovered.refocused);
        assert!(recovered.reresolved);
        assert_eq!(focus_calls, 1);
        assert_eq!(snap_calls, 1);
        assert_eq!(
            recovered.node.rect,
            (340, 520, 80, 24),
            "re-resolved node must carry updated rectangle from fresh snapshot"
        );
        assert_eq!(recovered.node.index, 5);
    }

    fn error_text(value: &Value) -> &str {
        value["content"][0]["text"]
            .as_str()
            .expect("tool errors carry text")
    }

    #[test]
    fn a_target_and_a_name_together_are_refused() {
        // Double addressing is the failure this stage exists to remove: one of
        // the two would silently win and the caller would never learn which.
        let err = target_arg(&json!({
            "target": {"name": "ok"},
            "name": "ok"
        }))
        .expect_err("both addresses must be refused");
        assert!(
            error_text(&err).contains("not both"),
            "{}",
            error_text(&err)
        );
    }

    #[test]
    fn the_name_shorthand_is_still_a_complete_target() {
        let target = target_arg(&json!({"name": "probe-toggle"})).expect("shorthand resolves");
        assert_eq!(
            target,
            cua_engine_access::target::Target::by_name("probe-toggle")
        );
    }

    #[test]
    fn a_missing_address_says_what_to_send() {
        let err = target_arg(&json!({})).expect_err("neither address is not a target");
        assert!(
            error_text(&err).contains("missing `target`"),
            "{}",
            error_text(&err)
        );
    }

    #[test]
    fn a_target_refuses_the_fields_that_double_address_it() {
        // `index` inside a target is the stale-index shortcut in new clothing.
        let err = target_arg(&json!({"target": {"name": "ok", "index": 4}}))
            .expect_err("unknown fields must not be ignored");
        assert!(
            error_text(&err).contains("index"),
            "say which field was refused: {}",
            error_text(&err)
        );
    }

    #[tokio::test]
    async fn wait_for_change_clamps_timeout_above_60000ms() {
        let windows = cua_io::list_windows(None, true).unwrap_or_default();
        if let Some(win) = windows.first() {
            let resp = call_tool(
                "wait_for_change",
                &json!({
                    "window": win.id,
                    "hash": 999_999_999_u64,
                    "timeout_ms": 120_000,
                }),
            )
            .await;
            assert_eq!(resp["isError"], false);
            let text = resp["content"][0]["text"].as_str().unwrap();
            let parsed: Value = serde_json::from_str(text).unwrap();
            assert_eq!(parsed["ok"], true);
            assert_eq!(parsed["changed"], true);
            assert_eq!(parsed["clamped"], true);
            assert_eq!(parsed["requested_timeout_ms"], 120_000);
            assert!(parsed["elapsed_ms"].is_number());
            assert!(parsed["hash"].is_number());
        }
    }

    #[tokio::test]
    async fn wait_for_change_normal_timeout_does_not_clamp() {
        let windows = cua_io::list_windows(None, true).unwrap_or_default();
        if let Some(win) = windows.first() {
            let resp = call_tool(
                "wait_for_change",
                &json!({
                    "window": win.id,
                    "hash": 999_999_999_u64,
                    "timeout_ms": 5_000,
                }),
            )
            .await;
            assert_eq!(resp["isError"], false);
            let text = resp["content"][0]["text"].as_str().unwrap();
            let parsed: Value = serde_json::from_str(text).unwrap();
            assert_eq!(parsed["ok"], true);
            assert_eq!(parsed["changed"], true);
            assert!(parsed.get("clamped").is_none());
            assert!(parsed.get("requested_timeout_ms").is_none());
        }
    }

    #[test]
    fn test_mcp_audit_sanitizes_parameters_and_never_leaks_secrets() {
        let sensitive = json!({
            "text": "my secret clipboard text",
            "token": "sk-ant-api03-very-secret-token",
            "password": "Password123!",
            "x": 500,
            "y": 300,
            "options": {
                "active": true,
                "note": "some note"
            },
            "empty": null
        });

        let sanitized = sanitize_audit_args(&sensitive);
        let serialized = serde_json::to_string(&sanitized).unwrap();

        // Must never leak content of strings
        assert!(!serialized.contains("my secret clipboard text"));
        assert!(!serialized.contains("very-secret-token"));
        assert!(!serialized.contains("Password123!"));
        assert!(!serialized.contains("some note"));

        // Must preserve parameter names
        assert!(sanitized.get("text").is_some());
        assert!(sanitized.get("token").is_some());
        assert!(sanitized.get("password").is_some());
        assert!(sanitized.get("x").is_some());
        assert!(sanitized.get("y").is_some());
        assert!(sanitized.get("options").is_some());
        assert!(sanitized.get("empty").is_some());

        // Check types and lengths
        assert_eq!(sanitized["text"]["type"], "string");
        assert_eq!(sanitized["text"]["len"], 24);
        assert_eq!(sanitized["token"]["type"], "string");
        assert_eq!(sanitized["token"]["len"], 30);
        assert_eq!(sanitized["x"]["type"], "number");
        assert_eq!(sanitized["options"]["type"], "object");
        assert_eq!(sanitized["options"]["len"], 2);
        assert_eq!(sanitized["empty"]["type"], "null");
    }

    static TEST_AUDIT_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn test_mcp_audit_logs_call_tool_single_and_replay_flag() {
        let _lock = TEST_AUDIT_SERIAL.lock().await;
        let temp_dir =
            std::env::temp_dir().join(format!("cua-mcp-audit-test-{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let log_file = temp_dir.join("audit.jsonl");
        AUDIT_OVERRIDE_PATH
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(log_file.clone());

        // 1. Normal tool call (deterministic filesystem read, no desktop dependency)
        let args1 = json!({
            "root": temp_dir.to_str().unwrap()
        });
        let res1 = call_tool_single("list_runs", &args1).await;
        assert_eq!(res1["isError"], false);

        // 2. replay_run call (will fail due to nonexistent dir, but must log with replay: true)
        let args2 = json!({
            "dir": "nonexistent_replay_dir_probe_test_999"
        });
        let res2 = call_tool_single("replay_run", &args2).await;
        assert_eq!(res2["isError"], true);

        // Read audit log
        let content = std::fs::read_to_string(&log_file).unwrap();
        let records: Vec<Value> = content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();

        let rec1 = records
            .iter()
            .find(|r| r["tool"] == "list_runs")
            .expect("audit log must contain list_runs entry");
        assert_eq!(rec1["tool"], "list_runs");
        assert_eq!(rec1["ok"], true);
        assert_eq!(rec1["status"], "ok");
        assert_eq!(rec1["effect"], "read_only");
        assert_eq!(rec1["replay"], false);
        assert_eq!(rec1["params"]["root"]["type"], "string");
        assert!(!serde_json::to_string(rec1)
            .unwrap()
            .contains(temp_dir.to_str().unwrap()));

        let rec2 = records
            .iter()
            .find(|r| r["tool"] == "replay_run")
            .expect("audit log must contain replay_run entry");
        assert_eq!(rec2["tool"], "replay_run");
        assert_eq!(rec2["ok"], false);
        assert_eq!(rec2["status"], "failed");
        assert_eq!(rec2["replay"], true);
        assert_eq!(rec2["params"]["dir"]["type"], "string");

        AUDIT_OVERRIDE_PATH
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_mcp_audit_failure_warns_and_does_not_break_tool_result() {
        let _lock = TEST_AUDIT_SERIAL.lock().await;
        // Point audit log to a directory path which cannot be opened as a file
        let temp_dir =
            std::env::temp_dir().join(format!("cua-mcp-audit-bad-{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        AUDIT_OVERRIDE_PATH
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(temp_dir.clone());

        // Tool call must still succeed and return normal response despite audit log failure
        let res = call_tool_single("list_runs", &json!({"root": temp_dir.to_str().unwrap()})).await;
        assert_eq!(res["isError"], false);
        assert!(res.get("content").is_some());

        AUDIT_OVERRIDE_PATH
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn tool_list_includes_fine_grained_browser_tools() {
        let names: Vec<String> = tool_defs()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        for expected in [
            "browser_open",
            "browser_close",
            "browser_navigate",
            "browser_state",
            "browser_click",
            "browser_type",
            "browser_console",
            "browser_network",
        ] {
            assert!(names.contains(&expected.to_string()), "missing {expected}");
        }
    }

    #[tokio::test]
    async fn browser_type_resolves_secret_env_without_leaking_value_and_gates_urls() {
        let missing = call_tool_single(
            "browser_type",
            &json!({ "selector": "#pw", "secret_env": "CUA_NONEXISTENT_SECRET_VAR_XYZ" }),
        )
        .await;
        assert_eq!(missing["isError"], true);
        assert!(
            missing["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("CUA_NONEXISTENT_SECRET_VAR_XYZ"),
            "actual missing payload: {missing}"
        );

        std::env::set_var("CUA_TEST_SECRET_TOKEN_M1", "super-secret-xyz");
        let (val, label) = resolve_browser_type_payload(&json!({
            "selector": "#pw",
            "secret_env": "CUA_TEST_SECRET_TOKEN_M1"
        }))
        .unwrap();
        assert_eq!(val, "super-secret-xyz");
        assert!(!label.contains("super-secret-xyz"));
        assert!(label.contains("CUA_TEST_SECRET_TOKEN_M1"));
        std::env::remove_var("CUA_TEST_SECRET_TOKEN_M1");

        let blocked_url = call_tool_single(
            "browser_open",
            &json!({ "start_url": "javascript:alert(1)" }),
        )
        .await;
        assert_eq!(blocked_url["isError"], true);
    }

    #[tokio::test]
    async fn tool_profile_core_filters_tool_list_and_includes_resume_task() {
        let all_resp = handle_request_with_profile(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            ToolProfile::All,
        )
        .await
        .unwrap();
        let all_names: Vec<&str> = all_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(all_names.contains(&"resume_task"));
        assert!(all_names.contains(&"drag"));

        let core_resp = handle_request_with_profile(
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            ToolProfile::Core,
        )
        .await
        .unwrap();
        let core_names: Vec<&str> = core_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(core_names.len() < all_names.len());
        assert!(core_names.contains(&"resume_task"));
        assert!(core_names.contains(&"browser_open"));
        assert!(!core_names.contains(&"drag"));
    }

    #[tokio::test]
    async fn tool_budget_guard_counts_and_schema_size() {
        // 管控：工具只许合并/替换，不许无上限堆。2026-12-29 用户拍板：super 由写死
        // 8 工具改为“8 门面常驻 + 按词频/上下文动态调优的原子池”，个数由 schema
        // 字符预算决定（默认 ≤24,000 字符、总数仍不超过全量目录 60），core/all 不变。
        for (profile, max_tools, max_schema_chars) in [
            (ToolProfile::Super, 60usize, 24_000usize),
            (ToolProfile::Core, 18, 32_000),
            (ToolProfile::All, 60, 100_000),
        ] {
            let resp = handle_request_with_profile(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
                profile,
            )
            .await
            .unwrap();
            let tools = resp["result"]["tools"].as_array().unwrap();
            assert!(
                tools.len() <= max_tools,
                "{profile:?} exposes {} tools, budget is {max_tools}",
                tools.len()
            );
            let schema_chars = serde_json::to_string(tools).unwrap().len();
            assert!(
                schema_chars <= max_schema_chars,
                "{profile:?} schema is {schema_chars} chars, budget is {max_schema_chars}"
            );
        }
    }

    #[tokio::test]
    async fn stop_on_unchanged_halts_chain_on_unchanged_step() {
        let _guard = TEST_GLOBAL_LOCK.lock().await;
        reset_concurrency_state();
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ran_clone = ran.clone();
        let res = call_tool_with(
            "click",
            &json!({
                "x": 10,
                "y": 10,
                "stop_on_unchanged": true,
                "observe": false,
                "then": [{ "do": "key", "combo": "Return" }]
            }),
            move |tool, _args| {
                let c = ran_clone.clone();
                async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tool_ok(format!("{tool} completed [effect=unchanged]"))
                }
            },
        )
        .await;
        assert_eq!(res["isError"], true);
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
        let text = res["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("stop_on_unchanged"));
    }

    #[test]
    fn focus_and_url_drift_guard_catches_unexpected_switches() {
        assert!(
            check_chain_focus_or_url_drift(Some(10), Some(10), Some("a.com"), Some("a.com"))
                .is_none()
        );
        assert!(check_chain_focus_or_url_drift(Some(10), Some(20), None, None).is_some());
        assert!(
            check_chain_focus_or_url_drift(None, None, Some("bank.com"), Some("evil.test"))
                .is_some()
        );
    }

    #[tokio::test]
    async fn launch_app_blocks_forbidden_apps_and_resume_task_rejects_traversal() {
        let blocked = call_tool_single("launch_app", &json!({ "app": "KeePassXC" })).await;
        assert_eq!(blocked["isError"], true);
        assert!(blocked["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN_APPS"));

        let bad_id = call_tool_single("resume_task", &json!({ "run_id": "../etc/passwd" })).await;
        assert_eq!(bad_id["isError"], true);

        let ok_id = call_tool_single("resume_task", &json!({ "run_id": "run-123" })).await;
        assert!(ok_id["isError"].is_null() || ok_id["isError"] == false);
    }

    #[test]
    fn mcp_audit_redacts_bearer_and_api_keys() {
        let _lock = MCP_AUDIT_MUTEX.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cua-audit-redact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audit.jsonl");
        *AUDIT_OVERRIDE_PATH.lock().unwrap() = Some(path.clone());
        drop(_lock);

        record_mcp_audit(
            "run_task",
            &json!({ "task": "Authorization: Bearer super_secret_token_999" }),
            &tool_err("failed with sk-ant-api03-abcdefghijklmnop123456"),
        );

        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(!contents.contains("super_secret_token_999"));
        assert!(!contents.contains("abcdefghijklmnop123456"));
        *AUDIT_OVERRIDE_PATH.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn browser_fill_form_and_extract_tools_are_registered_and_validated() {
        let all_resp = handle_request_with_profile(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            ToolProfile::All,
        )
        .await
        .unwrap();
        let all_names: Vec<&str> = all_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(all_names.len(), 60);
        assert!(all_names.contains(&"browser_fill_form"));
        assert!(all_names.contains(&"browser_extract"));
        assert!(all_names.contains(&"browser_batch_extract"));
        assert!(all_names.contains(&"pointer_control"));
        assert!(all_names.contains(&"sense"));
        assert!(all_names.contains(&"run_flow"));
        assert!(all_names.contains(&"skill"));

        let super_resp = handle_request_with_profile(
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
            ToolProfile::Super,
        )
        .await
        .unwrap();
        let super_names: Vec<&str> = super_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(
            super_names.len() >= 8 && super_names.len() <= 60,
            "adaptive super count out of range: {}",
            super_names.len()
        );
        let super_prefix: Vec<&str> = super_names.iter().take(8).copied().collect();
        assert_eq!(super_prefix, super::super_tools::SUPER_TOOL_NAMES);
        assert!(super_names.contains(&"run_flow"));
        assert!(super_names.contains(&"sense"));
        assert!(super_names.contains(&"skill"));
        assert!(super_names.contains(&"human"));

        let core_resp = handle_request_with_profile(
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            ToolProfile::Core,
        )
        .await
        .unwrap();
        let core_names: Vec<&str> = core_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(core_names.contains(&"pointer_control"));
        assert!(!chainable("pointer_control"));

        let missing_env = call_tool_single(
            "browser_fill_form",
            &json!({ "fields": [{ "selector": "#pw", "secret_env": "CUA_MISSING_PW_XYZ" }] }),
        )
        .await;
        assert_eq!(missing_env["isError"], true);
    }

    #[tokio::test]
    async fn pointer_control_switches_owner_and_updates_preferences() {
        let _guard = TEST_GLOBAL_LOCK.lock().await;
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-mcp-pointer-control-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let prev_prefs_path = std::env::var_os("CUA_HUB_PREFS_PATH");
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        cua_io::supervise::global_state().reset_running();

        let rel = call_tool_single("pointer_control", &json!({ "action": "release" })).await;
        assert_ne!(rel["isError"], true);
        let rel_json: Value =
            serde_json::from_str(rel["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(rel_json["owner"], "human");
        assert_eq!(rel_json["manual_hold"], true);

        let cfg = call_tool_single(
            "pointer_control",
            &json!({
                "action": "configure",
                "policy": "manual",
                "motion": "instant",
                "visual_cursor": false,
                "auto_resume_ms": 4200,
                "auto_release_after_action": true
            }),
        )
        .await;
        assert_ne!(cfg["isError"], true);
        let cfg_json: Value =
            serde_json::from_str(cfg["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(cfg_json["policy"], "manual");
        assert_eq!(cfg_json["motion"], "instant");
        assert_eq!(cfg_json["visual_cursor"], false);
        assert_eq!(cfg_json["auto_resume_ms"], 4200);
        assert_eq!(cfg_json["auto_release_after_action"], true);

        let acq = call_tool_single(
            "pointer_control",
            &json!({
                "action": "acquire",
                "policy": "auto_yield",
                "motion": "smooth",
                "visual_cursor": true,
                "auto_release_after_action": false
            }),
        )
        .await;
        assert_ne!(acq["isError"], true);
        let acq_json: Value =
            serde_json::from_str(acq["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(acq_json["owner"], "agent");
        assert_eq!(acq_json["manual_hold"], false);

        let bad = call_tool_single(
            "pointer_control",
            &json!({ "action": "configure", "policy": "bogus_policy" }),
        )
        .await;
        assert_eq!(bad["isError"], true);

        // Restore clean agent state while CUA_HUB_PREFS_PATH still points at the
        // isolated temp file so nothing is written to the real user prefs file.
        let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Agent);
        cua_io::supervise::global_state().reset_running();
        cua_io::control::refresh_prefs_if_disk_changed();
        match prev_prefs_path {
            Some(v) => std::env::set_var("CUA_HUB_PREFS_PATH", v),
            None => std::env::remove_var("CUA_HUB_PREFS_PATH"),
        }
        cua_io::control::refresh_prefs_if_disk_changed();
        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test]
    async fn mcp_acquire_and_toggle_cannot_steal_operator_hotkey_lock() {
        let _guard = TEST_GLOBAL_LOCK.lock().await;
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-mcp-operator-lock-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let prev_prefs_path = std::env::var_os("CUA_HUB_PREFS_PATH");
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        cua_io::control::refresh_prefs_if_disk_changed();
        cua_io::supervise::global_state().reset_running();
        let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Agent);

        // Legacy programmatic release -> acquire remains intact.
        let rel = call_tool_single("pointer_control", &json!({ "action": "release" })).await;
        assert_ne!(rel["isError"], true);
        let acq = call_tool_single("pointer_control", &json!({ "action": "acquire" })).await;
        assert_ne!(acq["isError"], true);
        let acq_json: Value =
            serde_json::from_str(acq["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(acq_json["manual_hold"], false);
        assert_eq!(acq_json["operator_hold"], false);

        // Human presses physical takeover hotkey -> operator_hold = true.
        assert_eq!(
            cua_io::supervise::handle_control_switch_hotkey(),
            cua_io::control::ControlOwner::Human
        );
        assert!(cua_io::supervise::is_operator_hold());

        // AI tries acquire and toggle over MCP -> both refused, lock untouched.
        let steal_acq = call_tool_single("pointer_control", &json!({ "action": "acquire" })).await;
        assert_eq!(steal_acq["isError"], true, "{steal_acq}");
        let steal_text = steal_acq["content"][0]["text"].as_str().unwrap_or("");
        assert!(steal_text.contains("operator_hold=true"), "{steal_text}");
        let steal_toggle =
            call_tool_single("pointer_control", &json!({ "action": "toggle" })).await;
        assert_eq!(steal_toggle["isError"], true, "{steal_toggle}");

        let st = call_tool_single("pointer_control", &json!({ "action": "status" })).await;
        let st_json: Value =
            serde_json::from_str(st["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(st_json["owner"], "human");
        assert_eq!(st_json["manual_hold"], true);
        assert_eq!(st_json["operator_hold"], true);

        // Self-test also refuses to run and never unlocks a human-held lock.
        let self_t = call_tool_single("pointer_control", &json!({ "action": "self_test" })).await;
        let st_self: Value =
            serde_json::from_str(self_t["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(st_self["ok"], false);
        #[cfg(windows)]
        assert_eq!(st_self["refused"], true);
        assert!(cua_io::supervise::is_manual_hold());
        assert!(cua_io::supervise::is_operator_hold());

        // Human presses physical hotkey again to hand control back (after dedupe window).
        std::thread::sleep(std::time::Duration::from_millis(380));
        assert_eq!(
            cua_io::supervise::handle_control_switch_hotkey(),
            cua_io::control::ControlOwner::Agent
        );
        assert!(!cua_io::supervise::is_operator_hold());
        assert!(!cua_io::supervise::is_manual_hold());

        // Clean up in isolated temp prefs before restoring previous env.
        let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Agent);
        cua_io::supervise::global_state().reset_running();
        cua_io::control::refresh_prefs_if_disk_changed();
        match prev_prefs_path {
            Some(v) => std::env::set_var("CUA_HUB_PREFS_PATH", v),
            None => std::env::remove_var("CUA_HUB_PREFS_PATH"),
        }
        cua_io::control::refresh_prefs_if_disk_changed();
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn browser_secret_error_redaction_never_leaks_secret_values() {
        let secret = "S3cr3t-P@ssw0rd!";
        let label = "<secret:env:APP_PASS>";
        let mismatch = format!(
            "FAILED: #pw reads \"S3CR3T-P@SSW0RD!\", not \"{secret}\" -- the text did not land"
        );
        let scrubbed = tools_browser::redact_secret_error(&mismatch, secret, label);
        assert!(!scrubbed.contains(secret));
        assert!(!scrubbed.contains("S3CR3T"));
        assert!(scrubbed.contains(label));

        let non_writable =
            "FAILED: target ref f0-9 is neither an input/textarea nor contenteditable";
        let kept = tools_browser::redact_secret_error(non_writable, secret, label);
        assert!(kept.contains("neither an input"));
        assert!(!kept.contains(secret));
    }

    #[test]
    fn attach_update_notice_injects_into_json_and_appends_to_plain_text() {
        let notice = crate::updater::UpdateNotice {
            status: "updated_pending_restart".into(),
            current_version: "v0.3.6".into(),
            target_version: "v0.3.7".into(),
            executable: "/usr/local/bin/cua-hub".into(),
            message: "cua-hub v0.3.7 installed; restart to activate".into(),
            last_error: None,
        };

        let mut json_res = protocol::tool_ok(json!({ "ok": true, "value": 42 }));
        protocol::attach_update_notice_to_tool_result(&mut json_res, &notice);
        let parsed: Value =
            serde_json::from_str(json_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["value"], 42);
        assert_eq!(parsed["_cua_hub_update_notice"]["target_version"], "v0.3.7");

        let mut text_res = json!({
            "content": [{ "type": "text", "text": "plain output" }],
            "isError": false
        });
        protocol::attach_update_notice_to_tool_result(&mut text_res, &notice);
        assert_eq!(text_res["content"].as_array().unwrap().len(), 2);
        assert!(text_res["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("v0.3.7"));
    }
}
