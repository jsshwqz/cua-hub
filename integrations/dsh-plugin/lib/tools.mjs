const OUTPUT_SCHEMA = {
  schema: {
    type: "object",
    additionalProperties: false,
    properties: {
      ok: { type: "boolean", required: true },
      result: { type: "string", required: true },
    },
  },
  render: (_args, value) => [{ type: "text", text: value.result }],
};

function compactArgs(obj) {
  const out = {};
  for (const [k, v] of Object.entries(obj || {})) {
    if (v !== undefined) {
      out[k] = v;
    }
  }
  return out;
}

async function runBridgeCall(bridge, toolName, args, timeoutMs) {
  try {
    const res = await bridge.callTool(toolName, compactArgs(args), timeoutMs);
    return {
      ok: res.ok,
      result: res.text,
    };
  } catch (err) {
    return {
      ok: false,
      result: `cua-hub error: ${err?.message || String(err)}`,
    };
  }
}

/**
 * Build the 14 DSH tool specifications backed by `bridge`.
 */
export function buildToolSpecs(bridge, { timeoutMs = 60000 } = {}) {
  return [
    {
      name: "cua_hub_list_windows",
      description:
        "List top-level visible windows (id, title, app, bounds, focused state) via cua-hub.",
      parameters: {},
      output: OUTPUT_SCHEMA,
      async execute() {
        return runBridgeCall(bridge, "list_windows", {}, timeoutMs);
      },
    },
    {
      name: "cua_hub_window_state",
      description:
        "Observe a desktop window's accessibility tree (diffed after first observation) and optional screenshot.",
      parameters: {
        window: {
          type: "string",
          required: true,
          description:
            "Target window id, title/app substring selector matching one window.",
        },
        include_text: {
          type: "boolean",
          description: "Include accessibility control tree (default: true).",
        },
        include_screenshot: {
          type: "boolean",
          description: "Include screenshot metadata/image (default: false).",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "window_state",
          {
            window: args.window,
            include_text: args.include_text ?? true,
            include_screenshot: args.include_screenshot ?? false,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_invoke_element",
      description:
        "Invoke a UI control by element_index from a cua_hub_window_state observation_id.",
      parameters: {
        observation_id: {
          type: "string",
          required: true,
          description: "Observation ID returned by cua_hub_window_state.",
        },
        element_index: {
          type: "integer",
          required: true,
          description: "1-based or indexed element number from window_state.",
        },
        window: {
          type: "string",
          description: "Optional window id/selector override.",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "invoke_element",
          {
            observation_id: args.observation_id,
            element_index: args.element_index,
            window: args.window,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_set_element_value",
      description:
        "Set the value/text of an editable UI control by element_index and observation_id.",
      parameters: {
        observation_id: {
          type: "string",
          required: true,
          description: "Observation ID returned by cua_hub_window_state.",
        },
        element_index: {
          type: "integer",
          required: true,
          description: "Element index from cua_hub_window_state.",
        },
        value: {
          type: "string",
          required: true,
          description: "Text value to set on the target element.",
        },
        window: {
          type: "string",
          description: "Optional window id/selector override.",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "set_element_value",
          {
            observation_id: args.observation_id,
            element_index: args.element_index,
            value: args.value,
            window: args.window,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_browser_open",
      description:
        "Open or attach a 4-mode CDP browser session (ephemeral, persistent, cdp_attach, steel_api).",
      parameters: {
        session_id: {
          type: "string",
          description: "Logical browser session name (default: 'default').",
        },
        transport: {
          type: "string",
          enum: ["ephemeral", "persistent", "cdp_attach", "steel_api"],
          description: "CDP transport mode.",
        },
        start_url: {
          type: "string",
          description: "Initial URL to open after launch.",
        },
        cdp_url: {
          type: "string",
          description: "Existing Chrome CDP endpoint for cdp_attach (e.g. http://127.0.0.1:9222).",
        },
        profile_dir: {
          type: "string",
          description: "Chrome profile directory for persistent transport.",
        },
        headed: {
          type: "boolean",
          description: "Launch visible browser window (default: false).",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "browser_open",
          {
            session_id: args.session_id,
            transport: args.transport,
            start_url: args.start_url,
            cdp_url: args.cdp_url,
            profile_dir: args.profile_dir,
            headed: args.headed,
            observe: false,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_browser_navigate",
      description:
        "Navigate an active cua-hub browser session to a URL (scheme-validated).",
      parameters: {
        url: {
          type: "string",
          required: true,
          description: "Destination http(s) URL.",
        },
        session_id: {
          type: "string",
          description: "Browser session id (default: 'default').",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "browser_navigate",
          {
            url: args.url,
            session_id: args.session_id,
            observe: false,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_browser_state",
      description:
        "Inspect the active browser tab URL, title, compact AX ref_ids (f0-N), and optional screenshot.",
      parameters: {
        session_id: {
          type: "string",
          description: "Browser session id (default: 'default').",
        },
        include_screenshot: {
          type: "boolean",
          description: "Include JPEG screenshot (default: false for Text-First speed).",
        },
        max_ax: {
          type: "integer",
          description: "Maximum accessibility nodes to return (default: 100).",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "browser_state",
          {
            session_id: args.session_id,
            include_screenshot: args.include_screenshot ?? false,
            max_ax: args.max_ax,
            observe: false,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_browser_click",
      description:
        "Click an element in a cua-hub browser session by ref_id (f0-42) or CSS/text selector.",
      parameters: {
        session_id: {
          type: "string",
          description: "Browser session id (default: 'default').",
        },
        ref_id: {
          type: "string",
          description: "Accessibility ref_id from cua_hub_browser_state (preferred).",
        },
        selector: {
          type: "string",
          description: "CSS or text selector fallback.",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "browser_click",
          {
            session_id: args.session_id,
            ref_id: args.ref_id,
            selector: args.selector,
            observe: false,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_browser_type",
      description:
        "Type into an input in a cua-hub browser session by ref_id or selector (supports secret_env).",
      parameters: {
        session_id: {
          type: "string",
          description: "Browser session id (default: 'default').",
        },
        ref_id: {
          type: "string",
          description: "Accessibility ref_id from cua_hub_browser_state.",
        },
        selector: {
          type: "string",
          description: "CSS or text selector fallback.",
        },
        text: {
          type: "string",
          description: "Plain text to enter (avoid for passwords).",
        },
        secret_env: {
          type: "string",
          description: "Environment variable name holding a secret to inject without exposing it.",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "browser_type",
          {
            session_id: args.session_id,
            ref_id: args.ref_id,
            selector: args.selector,
            text: args.text,
            secret_env: args.secret_env,
            observe: false,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_browser_close",
      description:
        "Close or detach a cua-hub browser session (cdp_attach leaves user browser tabs intact).",
      parameters: {
        session_id: {
          type: "string",
          description: "Browser session id (default: 'default').",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "browser_close",
          {
            session_id: args.session_id,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_pointer_control",
      description:
        "Switch Human/AI mouse & keyboard control ownership (status, acquire, release, toggle, configure) and configure visible smooth teach-mode pointer / cursor halo.",
      parameters: {
        action: {
          type: "string",
          enum: ["status", "acquire", "release", "toggle", "configure"],
          description: "Control lease action (default: 'status').",
        },
        policy: {
          type: "string",
          enum: ["manual", "auto_yield", "unrestricted"],
          description: "Arbitration policy: manual (human locked), auto_yield, or unrestricted.",
        },
        motion: {
          type: "string",
          enum: ["smooth", "instant"],
          description: "Pointer glide style: smooth (teach mode) or instant.",
        },
        visual_cursor: {
          type: "boolean",
          description: "Enable capture-immune AI cursor halo and click ripples.",
        },
        auto_resume_ms: {
          type: "integer",
          description: "Idle timeout (ms) before AI auto-resumes under auto_yield.",
        },
        auto_release_after_action: {
          type: "boolean",
          description: "Automatically release control back to Human after each action.",
        },
        show_bar: {
          type: "boolean",
          description: "Show or hide the interactive supervision control bar.",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        return runBridgeCall(
          bridge,
          "pointer_control",
          {
            action: args.action,
            policy: args.policy,
            motion: args.motion,
            visual_cursor: args.visual_cursor,
            auto_resume_ms: args.auto_resume_ms,
            auto_release_after_action: args.auto_release_after_action,
            show_bar: args.show_bar,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_run_flow",
      description:
        "Execute 1-30 deterministic desktop/browser steps in a single round-trip (focus, click, fill_form with secret_env, wait_for, assert, extract, pause_for_human) with background_preferred UIA/CDP priority.",
      parameters: {
        window: {
          type: "string",
          description: "Optional default desktop window id or title/app selector.",
        },
        session_id: {
          type: "string",
          description: "Optional default browser session id.",
        },
        background_preferred: {
          type: "boolean",
          description: "Prefer non-focus-stealing UIA patterns / background CDP tabs (default: true).",
        },
        steps_json: {
          type: "string",
          required: true,
          description: "JSON array of flow steps, e.g. [{\"op\":\"click\",\"selector\":\"role:Button && name:Save\"}].",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        let steps;
        try {
          steps = JSON.parse(args.steps_json || "[]");
        } catch (err) {
          return { ok: false, result: `Invalid steps_json: ${err.message}` };
        }
        if (!Array.isArray(steps) || steps.length === 0) {
          return { ok: false, result: "Invalid steps_json: expected a non-empty JSON array" };
        }
        return runBridgeCall(
          bridge,
          "run_flow",
          {
            window: args.window,
            session_id: args.session_id,
            background_preferred: args.background_preferred ?? true,
            steps,
          },
          timeoutMs,
        );
      },
    },
    {
      name: "cua_hub_skill",
      description:
        "Manage/record/replay zero-LLM micro-skills, run zero-token retro/prune, or check/install cua-hub updates (list, inspect, compile, run, delete, record_start, record_stop, record_status, retro, prune, update).",
      parameters: {
        action: {
          type: "string",
          required: true,
          enum: [
            "list",
            "inspect",
            "compile",
            "run",
            "delete",
            "record_start",
            "record_stop",
            "record_status",
            "retro",
            "prune",
            "update",
          ],
          description: "Skill, recorder, retro/prune, or self-update operation.",
        },
        name: {
          type: "string",
          description: "Skill name ([A-Za-z0-9_-]+).",
        },
        description: {
          type: "string",
          description: "Optional skill description for compile / record_stop.",
        },
        vars_json: {
          type: "string",
          description: "Optional JSON object of runtime variables for action=run.",
        },
        params_json: {
          type: "string",
          description:
            "Optional JSON object of parameter bindings {param: literal} for action=compile or record_stop.",
        },
        auto_parameterize: {
          type: "boolean",
          description:
            "Auto-extract typed values into {{param}} placeholders with defaults on record_stop (default: true).",
        },
        steps_json: {
          type: "string",
          description: "Optional JSON array of run_flow steps for action=compile.",
        },
        dry_run: {
          type: "boolean",
          description:
            "Preview steps without executing when action=run, or check only without installing when action=update.",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        const payload = {
          action: args.action,
          name: args.name,
          description: args.description,
          auto_parameterize: args.auto_parameterize,
          dry_run: args.dry_run,
        };
        if (args.vars_json && args.vars_json.trim() !== "") {
          try {
            payload.vars = JSON.parse(args.vars_json);
          } catch (err) {
            return { ok: false, result: `Invalid vars_json: ${err.message}` };
          }
        }
        if (args.params_json && args.params_json.trim() !== "") {
          try {
            payload.params = JSON.parse(args.params_json);
          } catch (err) {
            return { ok: false, result: `Invalid params_json: ${err.message}` };
          }
        }
        if (args.steps_json && args.steps_json.trim() !== "") {
          try {
            payload.steps = JSON.parse(args.steps_json);
          } catch (err) {
            return { ok: false, result: `Invalid steps_json: ${err.message}` };
          }
        }
        return runBridgeCall(bridge, "skill", payload, timeoutMs);
      },
    },
    {
      name: "cua_hub_call",
      description:
        "Invoke any cua-hub MCP tool by name with JSON arguments (e.g. sense, run_flow, extract, browser, skill, human, app_fast, raw, browser_fill_form, browser_extract, capture_window, run_task).",
      parameters: {
        tool: {
          type: "string",
          required: true,
          description: "Exact cua-hub MCP tool name.",
        },
        arguments_json: {
          type: "string",
          description: "JSON object string passed as tool arguments (default: '{}').",
        },
      },
      output: OUTPUT_SCHEMA,
      async execute(args) {
        let parsed = {};
        if (args.arguments_json && args.arguments_json.trim() !== "") {
          try {
            parsed = JSON.parse(args.arguments_json);
          } catch (err) {
            return {
              ok: false,
              result: `Invalid arguments_json: ${err.message}`,
            };
          }
          if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
            return {
              ok: false,
              result: "Invalid arguments_json: expected a JSON object",
            };
          }
        }
        return runBridgeCall(bridge, args.tool, parsed, timeoutMs);
      },
    },
  ];
}
