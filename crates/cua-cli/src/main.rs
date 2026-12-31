#![recursion_limit = "256"]

mod console;
mod demo_recorder;
mod elements;
mod jobs;
mod mcp;
mod observations;
mod orchestrator;
mod pointer;
mod replay;
mod runner;
mod skill_compiler;
mod updater;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use cua_core::Action;
use runner::{EngineArg, ProviderArg, RunOptions};

#[derive(Parser)]
#[command(
    name = "cua-hub",
    version,
    about = "Multi-engine computer use agent",
    long_about = "Drive a desktop through a vision model, with dry-run previews and a per-run audit log."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check display capture, input injection and model configuration.
    Doctor,
    /// Run offline hot-path micro-benchmarks and report p50 / p95 / max latency in ms.
    Bench {
        /// Number of benchmark rounds per workload.
        #[arg(long, default_value_t = 30)]
        rounds: usize,
        /// Emit machine-readable JSON instead of a formatted table.
        #[arg(long)]
        json: bool,
    },
    /// Capture the primary display to a PNG file.
    Capture {
        #[arg(default_value = "capture.png")]
        output: PathBuf,
    },
    /// Click at physical screen coordinates (no model involved).
    Click {
        x: i32,
        y: i32,
        /// Right button instead of left.
        #[arg(long)]
        right: bool,
        /// Double click.
        #[arg(long)]
        double: bool,
    },
    /// Send a key chord, e.g. "ctrl+esc" or "Return".
    Key { combo: String },
    /// Find a control by accessible name and print its rectangle.
    Find {
        name: String,
        #[arg(long, default_value_t = 300)]
        max_nodes: usize,
        #[arg(long, default_value_t = 6)]
        depth: usize,
    },
    /// Find a control by name and click its center.
    Invoke {
        name: String,
        #[arg(long, default_value_t = 300)]
        max_nodes: usize,
        #[arg(long, default_value_t = 6)]
        depth: usize,
    },
    /// Print the Windows accessibility tree of the desktop.
    Tree {
        #[arg(long, default_value_t = 150)]
        max_nodes: usize,
        /// How deep to descend in the tree.
        #[arg(long, default_value_t = 5)]
        depth: usize,
        /// Emit JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Run a natural-language task on this machine.
    Run {
        /// What to do, in natural language.
        task: String,
        /// Hard limit on agent steps.
        #[arg(long, default_value_t = 30)]
        max_steps: u32,
        /// Skip confirmation for medium-risk actions.
        #[arg(long, env = "CUA_HUB_YES")]
        yes: bool,
        /// Permit high-risk (destructive) actions. Never implied by --yes.
        #[arg(long)]
        allow_high: bool,
        /// Pre-approve a named command prefix (repeatable; merges with CUA_HUB_ALLOW_PREFIXES).
        #[arg(long = "allow-prefix")]
        allow_prefix: Vec<String>,
        /// Plan one step only; never touches the machine.
        #[arg(long)]
        dry_run: bool,
        /// Force an engine instead of auto-routing.
        #[arg(long, value_enum)]
        engine: Option<EngineArg>,
        /// Model provider for the vision engine.
        #[arg(long, value_enum, default_value_t = ProviderArg::Auto)]
        provider: ProviderArg,
        /// Override the vision model name.
        #[arg(long, env = "CUA_HUB_MODEL")]
        model: Option<String>,
        /// Longest screenshot edge sent to the model.
        #[arg(long, default_value_t = 1568)]
        max_edge: u32,
        /// Directory for screenshots and the JSONL step log.
        #[arg(long)]
        run_dir: Option<PathBuf>,
        /// Milliseconds to wait after a mutating action before the next screenshot.
        #[arg(long, default_value_t = 600)]
        settle_ms: u64,
        /// Include a shallow accessibility tree alongside each screenshot.
        #[arg(long)]
        ui_tree: bool,
        /// Include the unified element registry (access+OCR, reading-only
        /// numbers) alongside each screenshot.
        #[arg(long)]
        ui_elements: bool,
        /// Supervision mode: interactive control bar (clickable, draggable,
        /// hidden from screen captures) + human takeover — real physical
        /// input pauses the agent; Ctrl+Alt+O toggles the bar; ✕ ends the
        /// process gracefully. Defaults to true on desktop.
        #[arg(long, conflicts_with = "no_supervise")]
        supervise: bool,
        /// Run in pure background without the supervision control bar.
        #[arg(long)]
        no_supervise: bool,
        /// Control ownership policy: `manual` (no auto-resume), `auto_yield`, or `unrestricted`.
        #[arg(long, env = "CUA_HUB_CONTROL_POLICY")]
        control_policy: Option<String>,
        /// Pointer movement style: `smooth` (teach glide) or `instant`.
        #[arg(long, env = "CUA_HUB_POINTER_MOTION")]
        pointer_motion: Option<String>,
        /// Non-obstructive visual indicator mode: `ambient`, `cursor_only`, `border_only`, or `off`.
        #[arg(long, env = "CUA_HUB_VISUAL_MODE")]
        visual_mode: Option<String>,
        /// Show the browser window for browser-routed tasks.
        #[arg(long)]
        browser_headed: bool,
    },
    /// Drive a headless (or visible) Chromium through a natural-language task.
    Browser {
        /// What to do, in natural language.
        task: String,
        #[arg(long, default_value_t = 15)]
        max_steps: u32,
        /// Plan one step without acting.
        #[arg(long)]
        dry_run: bool,
        /// Show the browser window.
        #[arg(long)]
        headed: bool,
        /// Override the model name.
        #[arg(long, env = "CUA_HUB_MODEL")]
        model: Option<String>,
        #[arg(long)]
        run_dir: Option<PathBuf>,
        /// Optional page to open before the loop starts.
        #[arg(long)]
        start_url: Option<String>,
        /// Skip confirmation for medium-risk browser actions.
        #[arg(long, env = "CUA_HUB_YES")]
        yes: bool,
        /// Permit high-risk actions (arbitrary JavaScript in the page).
        /// Never implied by --yes.
        #[arg(long)]
        allow_high: bool,
        /// Attach to an existing Chromium debugger (`http://...`, `ws://...`, or `DevToolsActivePort` path).
        #[arg(long)]
        cdp_url: Option<String>,
        /// Reuse a persistent `--user-data-dir` Chrome/Edge profile directory (`--disable-sync`).
        #[arg(long)]
        profile_dir: Option<PathBuf>,
        /// Connect via a Steel-compatible HTTP session API (`POST /v1/sessions`).
        #[arg(long)]
        steel_api: Option<String>,
        /// Permit `file://`, `data:`, or `chrome://` URLs (`false` by default).
        #[arg(long)]
        allow_unsafe_schemes: bool,
        /// Optional fast text-only System 1 decision model (`CUA_HUB_BROWSER_SYSTEM1_MODEL`).
        #[arg(long, env = "CUA_HUB_BROWSER_SYSTEM1_MODEL")]
        system1: Option<String>,
    },
    /// Plan a task across browser/code/vision engines and execute the steps.
    Orchestrate {
        /// Goal in natural language.
        task: String,
        /// Print the plan only.
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value_t = 6)]
        max_plan_steps: usize,
        /// Step budget for each engine sub-run.
        #[arg(long, default_value_t = 10)]
        max_steps: u32,
        /// Extra attempts per step with the failure fed back.
        #[arg(long, default_value_t = 1)]
        retries: u32,
        /// How many times a failed step may trigger a new plan.
        #[arg(long, default_value_t = 1)]
        max_replans: usize,
        #[arg(long, env = "CUA_HUB_MODEL")]
        model: Option<String>,
        /// Show the browser window if a browser step runs.
        #[arg(long)]
        headed: bool,
        /// Run medium-risk actions without prompting. Without it, a medium-risk
        /// step needs a typed confirmation (or fails in a non-interactive shell).
        #[arg(long, env = "CUA_HUB_YES")]
        yes: bool,
        /// Permit destructive commands planned by the model.
        #[arg(long)]
        allow_high: bool,
        /// Pre-approve a named command prefix (repeatable; merges with CUA_HUB_ALLOW_PREFIXES).
        #[arg(long = "allow-prefix")]
        allow_prefix: Vec<String>,
        #[arg(long)]
        run_dir: Option<PathBuf>,
    },
    /// List recent runs under .runs (newest first).
    Runs {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Directory that holds run folders.
        #[arg(long, default_value = ".runs")]
        root: PathBuf,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Replay a recorded run (steps.jsonl) step by step.
    Replay {
        /// Run directory, e.g. .runs/20261020-120000
        dir: PathBuf,
        /// Print the plan without touching the machine.
        #[arg(long)]
        dry_run: bool,
        /// Allow medium-risk actions without prompting.
        #[arg(long, env = "CUA_HUB_YES")]
        yes: bool,
        /// Permit destructive commands.
        #[arg(long)]
        allow_high: bool,
        /// Pre-approve a named command prefix (repeatable; merges with CUA_HUB_ALLOW_PREFIXES).
        #[arg(long = "allow-prefix")]
        allow_prefix: Vec<String>,
        /// Replay only records with index < N.
        #[arg(long)]
        max_steps: Option<u32>,
    },
    /// Serve the local web console: live screen, jobs and cancellation.
    Console {
        /// Bind address. Loopback by default; remote binds need CUA_HUB_MCP_TOKEN.
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
    },
    /// Speak MCP over stdio (or HTTP with --http) so other agents can drive
    /// this machine.
    Serve {
        /// Bind an HTTP endpoint instead of stdio, e.g. 127.0.0.1:8765.
        #[arg(long)]
        http: Option<String>,
        /// Mount the supervision control bar for the whole server lifetime:
        /// it shows standby between tasks and every supervised task attaches
        /// to it. Ctrl+Alt+O toggles it; ✕ ends the server gracefully.
        #[arg(long, conflicts_with = "no_supervise")]
        supervise: bool,
        /// Run in pure background without mounting the supervision control bar.
        #[arg(long)]
        no_supervise: bool,
        /// Control ownership policy: `manual`, `auto_yield`, or `unrestricted`.
        #[arg(long, env = "CUA_HUB_CONTROL_POLICY")]
        control_policy: Option<String>,
        /// Pointer movement style: `smooth` (teach glide) or `instant`.
        #[arg(long, env = "CUA_HUB_POINTER_MOTION")]
        pointer_motion: Option<String>,
        /// Non-obstructive visual indicator mode: `ambient`, `cursor_only`, `border_only`, or `off`.
        #[arg(long, env = "CUA_HUB_VISUAL_MODE")]
        visual_mode: Option<String>,
        /// Tool exposure profile: `super` (8 facades + adaptive high-frequency atomic tools), `core` (~18 essential tools), or `all` (default).
        #[arg(long, value_enum, env = "CUA_HUB_TOOLS", default_value_t = mcp::ToolProfile::All)]
        tools: mcp::ToolProfile,
    },
    /// Atomic browser session & DOM control commands (JSON output).
    BrowserCtl {
        #[command(subcommand)]
        action: BrowserCtlCmd,
    },
    /// Atomic desktop window, UIA, input, and app-approval commands.
    DesktopCtl {
        #[command(subcommand)]
        action: DesktopCtlCmd,
    },
    /// Manage single-instance background autostart registration (no duplicate daemons).
    Autostart {
        #[command(subcommand)]
        action: AutostartCmd,
    },
    /// Generate ready-to-paste MCP client configuration snippets.
    McpConfig {
        #[arg(long, value_enum, default_value_t = McpClientArg::Json)]
        client: McpClientArg,
        /// Optional HTTP endpoint URL (if omitted, emits stdio config).
        #[arg(long)]
        http: Option<String>,
        /// Tool profile embedded in stdio command arguments.
        #[arg(long, value_enum, default_value_t = mcp::ToolProfile::All)]
        tools: mcp::ToolProfile,
    },
    /// Self-update `cua-hub` and installed Agent `SKILL.md` files from GitHub Releases.
    Update {
        /// Only check if a newer release is available.
        #[arg(long)]
        check: bool,
        /// Install or pin a specific release tag/version (e.g. `0.2.1` or `v0.2.1`).
        #[arg(long)]
        version: Option<String>,
        /// Also install `SKILL.md` to `~/.gemini/config/skills/cua-hub/` if not present yet.
        #[arg(long, default_value_t = true)]
        install_skill: bool,
    },
    /// Compile successful run trajectories into zero-LLM parameterized micro-skills.
    Skill {
        #[command(subcommand)]
        action: SkillCmd,
    },
    /// Zero-LLM-token retrospective diagnostics over SQLite run history, with optional stale cache/run pruning.
    Retro {
        /// Number of most recent runs to analyze (1..=500).
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Emit machine-readable JSON instead of a formatted report.
        #[arg(long)]
        json: bool,
        /// Prune stale `element_cache` entries and old finished `runs`/`run_steps` (never deletes active or paused runs).
        #[arg(long)]
        prune: bool,
        /// Age cutoff in days when `--prune` is passed.
        #[arg(long, default_value_t = 30)]
        max_age_days: u32,
        /// Maximum hot `element_cache` entries kept when `--prune` is passed.
        #[arg(long, default_value_t = 2000)]
        max_cache: usize,
        /// Maximum finished runs kept when `--prune` is passed.
        #[arg(long, default_value_t = 500)]
        max_runs: usize,
    },
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Compile a recorded `.runs/<id>` directory into a reusable micro-skill under `data/skills/`.
    Compile {
        /// Output skill name (`[A-Za-z0-9_-]+`).
        name: String,
        /// Path to recorded run directory containing `steps.jsonl`.
        #[arg(long)]
        run_dir: PathBuf,
        /// Parameter bindings as `key=literal_value` to parameterize out of actions.
        #[arg(long = "param")]
        params: Vec<String>,
    },
    /// List compiled micro-skills.
    List,
    /// Inspect a compiled micro-skill JSON definition.
    Inspect { name: String },
    /// Delete a compiled micro-skill from `data/skills/`.
    Delete { name: String },
    /// Record a live human desktop demonstration (`Ctrl+Alt+R` or Enter to finish) and compile it into a parameterized `run_flow` micro-skill.
    Record {
        /// Output skill name (`[A-Za-z0-9_-]+`).
        name: String,
        /// Optional description saved into the skill manifest.
        #[arg(long, default_value = "")]
        description: String,
        /// Optional fixed recording duration in seconds (if omitted, press Enter or `Ctrl+Alt+R` to stop).
        #[arg(long)]
        duration_secs: Option<u64>,
        /// Explicit parameter bindings (`key=literal_value`).
        #[arg(long = "param")]
        params: Vec<String>,
        /// Disable automatic template extraction of typed text inputs.
        #[arg(long)]
        no_auto_param: bool,
    },
    /// Start background demonstration recording (for HTTP / daemon control).
    RecordStart {
        #[arg(long)]
        name: Option<String>,
    },
    /// Query current demonstration recorder status.
    RecordStatus,
    /// Stop active demonstration recording and compile into a `run_flow` micro-skill.
    RecordStop {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long = "param")]
        params: Vec<String>,
        #[arg(long)]
        no_auto_param: bool,
    },
    /// Run a compiled micro-skill deterministically with zero LLM calls.
    Run {
        name: String,
        /// Variable substitutions as `key=value`.
        #[arg(long = "var")]
        vars: Vec<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, env = "CUA_HUB_YES")]
        yes: bool,
        #[arg(long)]
        allow_high: bool,
    },
}

#[derive(Subcommand)]
enum BrowserCtlCmd {
    /// Open or attach a persistent CDP browser session.
    Open {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long, default_value = "ephemeral")]
        transport: String,
        #[arg(long)]
        headed: bool,
        #[arg(long)]
        start_url: Option<String>,
        #[arg(long)]
        cdp_url: Option<String>,
        #[arg(long)]
        profile_dir: Option<PathBuf>,
    },
    /// Close or detach a browser session.
    Close {
        #[arg(long, default_value = "default")]
        session: String,
    },
    /// Navigate to a URL.
    Navigate {
        #[arg(long, default_value = "default")]
        session: String,
        url: String,
    },
    /// Inspect page state, accessibility candidates, and URL.
    State {
        #[arg(long, default_value = "default")]
        session: String,
    },
    /// Click a CSS or `text=` selector.
    Click {
        #[arg(long, default_value = "default")]
        session: String,
        selector: String,
    },
    /// Type text or an env secret into a selector.
    Type {
        #[arg(long, default_value = "default")]
        session: String,
        selector: String,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        secret_env: Option<String>,
    },
    /// Read ring-buffered console messages.
    Console {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long, default_value_t = 50)]
        limit: u64,
    },
    /// Read ring-buffered network events.
    Network {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long, default_value_t = 50)]
        limit: u64,
    },
    /// Fill multiple form fields in one call via JSON array (`[{selector|ref_id, text|secret_env}]`).
    FillForm {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long)]
        fields_json: String,
        #[arg(long, default_value_t = true)]
        stop_on_error: bool,
    },
    /// Extract structured JSON (`tables`, `fields`, `links`, `text`) from the active page.
    Extract {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long, default_value = "tables")]
        mode: String,
        #[arg(long, default_value_t = 20)]
        limit: u64,
    },
}

#[derive(Subcommand)]
enum DesktopCtlCmd {
    /// List visible windows.
    Windows {
        #[arg(long)]
        query: Option<String>,
    },
    /// Discover installed desktop applications.
    Apps {
        #[arg(long)]
        query: Option<String>,
    },
    /// Launch a desktop application (guarded by FORBIDDEN_APPS).
    Launch { app: String },
    /// Focus a window by id or selector (guarded by HostGuard).
    Focus {
        /// Window id (numeric string), exact/substring title, or app name.
        #[arg(conflicts_with = "id")]
        window: Option<String>,
        /// Focus by numeric window id (matches `desktop-ctl windows` `id` field).
        #[arg(long = "id", alias = "hwnd", value_name = "WINDOW_ID")]
        id: Option<String>,
    },
    /// Capture screen info.
    ScreenInfo,
    /// Click screen coordinates.
    Click { x: i64, y: i64 },
    /// Type text at current focus.
    Type { text: String },
    /// Send a key chord.
    Key { combo: String },
    /// Add an application to the persistent `app-approvals.json` store with optional capability tier & TTL.
    ApproveApp {
        app: String,
        /// Capability tier: `full`, `click_only`, or `read_only`.
        #[arg(long, default_value = "full")]
        access: String,
        /// Optional approval lifetime in seconds (omitted = persistent).
        #[arg(long)]
        ttl_secs: Option<u64>,
    },
    /// Remove an application from `app-approvals.json`.
    RevokeApp { app: String },
    /// List approved applications and active capability policies.
    ListApprovedApps,
    /// Manage safe repeatable dialog auto-handling rules (`data/dialog-rules.json`).
    DialogRule {
        /// Action: `list`, `add`, or `remove`.
        action: String,
        /// Rule identifier (required for `add` and `remove`).
        #[arg(long)]
        id: Option<String>,
        /// Target process/app name (required for `add`).
        #[arg(long)]
        app: Option<String>,
        /// Substring required in dialog title (required for `add`).
        #[arg(long)]
        title_contains: Option<String>,
        /// Optional substring required in dialog body text.
        #[arg(long)]
        text_contains: Option<String>,
        /// Keyboard chord to send on match (default: `Return`; mutually exclusive with `--selector`).
        #[arg(long)]
        combo: Option<String>,
        /// Semantic button selector to invoke on match (e.g. `name:OK`).
        #[arg(long)]
        selector: Option<String>,
        /// Optional rule lifetime in seconds.
        #[arg(long)]
        ttl_secs: Option<u64>,
    },
    /// Inspect or switch Human/AI control ownership and visual teach-mode pointer settings.
    Control {
        /// Action: status, acquire, release, toggle, or configure
        #[arg(default_value = "status")]
        action: String,
        /// Control policy: manual, auto_yield, or unrestricted
        #[arg(long)]
        policy: Option<String>,
        /// Pointer motion: smooth or instant
        #[arg(long)]
        motion: Option<String>,
        /// Enable or disable capture-immune AI cursor halo overlay
        #[arg(long)]
        visual_cursor: Option<bool>,
        /// Visual indicator mode: ambient, cursor_only, border_only, off, or cycle
        #[arg(long)]
        visual_mode: Option<String>,
        /// Auto-resume delay (ms) under auto_yield policy
        #[arg(long)]
        auto_resume_ms: Option<u64>,
        /// Hand control back to Human automatically after each desktop action
        #[arg(long)]
        auto_release_after_action: Option<bool>,
        /// Show or hide the interactive desktop supervision bar
        #[arg(long)]
        show_bar: Option<bool>,
    },
}

#[derive(Subcommand)]
enum AutostartCmd {
    /// Inspect local systemd user unit / autostart template status.
    Status,
    /// Install single-instance Linux systemd user unit (prints Windows PowerShell on non-Linux).
    Install {
        #[arg(long)]
        http: Option<String>,
        #[arg(long, value_enum, default_value_t = mcp::ToolProfile::All)]
        tools: mcp::ToolProfile,
    },
    /// Remove Linux systemd user unit.
    Uninstall,
    /// Print OS-specific autostart template (`systemd` or `powershell`).
    RenderTemplate {
        #[arg(long, default_value = "auto")]
        target: String,
        #[arg(long)]
        http: Option<String>,
        #[arg(long, value_enum, default_value_t = mcp::ToolProfile::All)]
        tools: mcp::ToolProfile,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
enum McpClientArg {
    Json,
    ClaudeDesktop,
    ClaudeCode,
    Cursor,
    Antigravity,
    Codex,
}

fn resolve_focus_selector(window: Option<String>, id: Option<String>) -> Result<String> {
    let pick = id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| window.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    match pick {
        Some(s) => Ok(s.to_string()),
        None => anyhow::bail!(
            "focus needs a window id or selector. Examples:\n  cua-hub desktop-ctl focus 123456\n  cua-hub desktop-ctl focus --id 123456   (or --hwnd 123456)\n  cua-hub desktop-ctl focus Notepad\nRun `cua-hub desktop-ctl windows` to list numeric window ids."
        ),
    }
}

fn default_log_filter() -> String {
    // Internal Win32/FFI probes for non-critical metadata (e.g. enumerating
    // protected system processes' module paths/version info) fail with
    // access-denied / resource-not-found by design and are handled by fallback
    // code; do not flood the CLI's stderr with ERROR lines on every invocation.
    "cua_hub=info,windows=off,windows_core=off,xcap=off,warn".to_string()
}

fn log_show_target() -> bool {
    std::env::var("CUA_HUB_LOG_TARGET")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
}

fn main() -> Result<()> {
    let result = run_main();
    // Ensure NIM_DELETE runs on normal exit instead of relying on Drop of a
    // `OnceLock` static (which Rust never drops on process exit).
    cua_io::supervise::shutdown_passive_visual_hud();
    result
}

fn run_main() -> Result<()> {
    // One physical-pixel coordinate space for capture, accessibility and input.
    cua_io::make_dpi_aware();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_log_filter().into()),
        )
        .with_target(log_show_target())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Doctor => doctor(),
        Command::Bench { rounds, json } => cmd_bench(rounds, json),
        Command::Capture { output } => capture(&output),
        Command::Click {
            x,
            y,
            right,
            double,
        } => {
            let action = Action::Click {
                at: cua_core::Point::new(x, y),
                button: if right {
                    cua_core::MouseButton::Right
                } else {
                    cua_core::MouseButton::Left
                },
                double,
            };
            cua_io::apply(&action, 1.0)?;
            println!("clicked ({x},{y})");
            Ok(())
        }
        Command::Key { combo } => {
            let action = Action::Key {
                combo: combo.clone(),
            };
            cua_io::apply(&action, 1.0)?;
            println!("sent key {combo}");
            Ok(())
        }
        Command::Find {
            name,
            max_nodes,
            depth,
        } => {
            let target = cua_engine_access::target::Target::by_name(&name);
            match cua_engine_access::find_target(&target, max_nodes, depth) {
                Ok(node) => {
                    let (x, y, w, h) = node.rect;
                    println!(
                        "{} \"{}\" at ({x},{y},{w},{h}) center=({},{})",
                        node.control_type,
                        node.name,
                        x + w / 2,
                        y + h / 2
                    );
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        }
        Command::Invoke {
            name,
            max_nodes,
            depth,
        } => {
            let target = cua_engine_access::target::Target::by_name(&name);
            // Prefer the accessibility action: no pointer movement, works when the
            // control is covered by another window.
            if let Some(report) = cua_engine_access::invoke_target(&target, max_nodes, depth)? {
                println!(
                    "invoked {} \"{}\" via accessibility pattern; effect={}",
                    report.node.control_type,
                    report.node.name,
                    report.effect.as_str()
                );
                return Ok(());
            }
            let node = cua_engine_access::find_target(&target, max_nodes, depth)?;
            let (x, y, w, h) = node.rect;
            let action = Action::Click {
                at: cua_core::Point::new(x + w / 2, y + h / 2),
                button: cua_core::MouseButton::Left,
                double: false,
            };
            // UIA reports DPI-virtualized (logical) rectangles, which is the
            // same space enigo accepts on Windows: no scaling needed.
            cua_io::apply(&action, 1.0)?;
            println!(
                "clicked {} \"{}\" at ({},{})",
                node.control_type,
                node.name,
                x + w / 2,
                y + h / 2
            );
            Ok(())
        }
        Command::Tree {
            max_nodes,
            depth,
            json,
        } => {
            let snapshot = cua_engine_access::snapshot(max_nodes, depth)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                print!("{}", snapshot.to_text());
            }
            Ok(())
        }
        Command::Run {
            task,
            max_steps,
            yes,
            allow_high,
            allow_prefix,
            dry_run,
            engine,
            provider,
            model,
            max_edge,
            run_dir,
            settle_ms,
            ui_tree,
            ui_elements,
            supervise: _,
            no_supervise,
            control_policy,
            pointer_motion,
            visual_mode,
            browser_headed,
        } => {
            demo_recorder::ensure_resolver_registered();
            apply_cli_control_flags(
                control_policy.as_deref(),
                pointer_motion.as_deref(),
                visual_mode.as_deref(),
                no_supervise,
            )?;
            let runtime = tokio::runtime::Runtime::new()?;
            let report = runtime.block_on(runner::run_task(RunOptions {
                task,
                max_steps,
                yes,
                allow_high,
                allow_prefixes: merge_allow_prefixes(allow_prefix),
                dry_run,
                engine: engine.map(Into::into),
                provider,
                model,
                max_edge,
                run_dir,
                settle_ms,
                ui_tree,
                ui_elements,
                supervise: !no_supervise,
                browser_headed,
                approver: None,
            }))?;
            if !report.is_success() {
                bail!("{}", report.summary());
            }
            Ok(())
        }
        Command::Browser {
            task,
            max_steps,
            dry_run,
            headed,
            model,
            run_dir,
            start_url,
            yes,
            allow_high,
            cdp_url,
            profile_dir,
            steel_api,
            allow_unsafe_schemes,
            system1,
        } => {
            let transport = cua_engine_browser::BrowserTransport::from_options(
                None,
                profile_dir,
                cdp_url,
                steel_api,
                None,
            )?;
            let runtime = tokio::runtime::Runtime::new()?;
            let report = runtime.block_on(cua_engine_browser::run_task(
                cua_engine_browser::BrowserRunOptions {
                    task,
                    max_steps,
                    dry_run,
                    model,
                    headed,
                    start_url,
                    run_dir,
                    screenshot_quality: 70,
                    max_tokens: None,
                    indicate_mouse: None,
                    pointer: Some(crate::pointer::pointer_mover()),
                    yes,
                    allow_high,
                    // A CLI run has no client to ask, so the gate falls back to the
                    // terminal prompt it uses for every other engine.
                    approver: None,
                    timeout: None,
                    cancel: None,
                    transport,
                    target_query: None,
                    allow_unsafe_schemes,
                    system1_model: system1,
                },
            ))?;
            if !report.outcome.is_success() {
                bail!("{}", report.outcome.summary(report.steps));
            }
            Ok(())
        }
        Command::Orchestrate {
            task,
            dry_run,
            max_plan_steps,
            max_steps,
            retries,
            max_replans,
            model,
            headed,
            yes,
            allow_high,
            allow_prefix,
            run_dir,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let report = runtime.block_on(orchestrator::run(orchestrator::OrchestrateOptions {
                task,
                dry_run,
                max_plan_steps,
                max_steps_per_engine: max_steps,
                retries_per_step: retries,
                max_replans,
                model,
                headed,
                yes,
                allow_high,
                allow_prefixes: merge_allow_prefixes(allow_prefix),
                run_dir,
                // A terminal is the approver here: `confirm` prompts on stdin.
                approver: None,
            }))?;
            println!("{}", report.summary());
            if !report.success {
                bail!("orchestration failed");
            }
            Ok(())
        }
        Command::Runs { limit, root, json } => {
            let runs = replay::list_runs(&root, limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&runs)?);
            } else if runs.is_empty() {
                println!("no runs under {}", root.display());
            } else {
                for r in runs {
                    println!(
                        "{}  {:>3} steps  {:<40}  {}",
                        r.modified,
                        r.steps,
                        truncate(&r.task, 40),
                        r.outcome
                    );
                    println!("    {}", r.dir.display());
                }
            }
            Ok(())
        }
        Command::Replay {
            dir,
            dry_run,
            yes,
            allow_high,
            allow_prefix,
            max_steps,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let report = runtime.block_on(replay::replay(replay::ReplayOptions {
                dir,
                dry_run,
                yes,
                allow_high,
                allow_prefixes: merge_allow_prefixes(allow_prefix),
                max_steps,
                approver: None,
            }))?;
            println!("{}", report.summary());
            Ok(())
        }
        Command::Console { bind } => {
            let runtime = tokio::runtime::Runtime::new()?;
            spawn_background_update(&runtime);
            runtime.block_on(console::serve(&bind))
        }
        Command::Serve {
            http,
            supervise,
            no_supervise,
            control_policy,
            pointer_motion,
            visual_mode,
            tools,
        } => {
            demo_recorder::ensure_resolver_registered();
            apply_cli_control_flags(
                control_policy.as_deref(),
                pointer_motion.as_deref(),
                visual_mode.as_deref(),
                no_supervise,
            )?;
            cua_io::supervise::init_passive_visual_hud();
            // Mount the control bar for the whole server lifetime when asked:
            // standby between tasks, every supervised task attaches to it.
            if supervise && !no_supervise {
                let _bar = cua_io::supervise::ensure(true, "", 0);
            }
            // Always mount physical-input takeover hooks and manual hotkeys from startup.
            // Under --no-supervise the legacy bar stays hidden (InputOnly) while hooks stay live.
            let _hooks = cua_io::supervise::ensure_for_input();
            let runtime = tokio::runtime::Runtime::new()?;
            if std::env::var("CUA_HUB_AUTO_PRUNE").as_deref() != Ok("0") {
                if let Some(db) = cua_core::state::global_db() {
                    let _ = db.prune_stale(30, 2000, 500);
                }
            }
            spawn_background_update(&runtime);
            match http {
                Some(bind) => runtime.block_on(mcp::serve_http_with_profile(&bind, tools)),
                None => runtime.block_on(mcp::serve_with_profile(tools)),
            }
        }
        Command::BrowserCtl { action } => run_browser_ctl(action),
        Command::DesktopCtl { action } => run_desktop_ctl(action),
        Command::Autostart { action } => run_autostart(action),
        Command::McpConfig {
            client,
            http,
            tools,
        } => {
            let cfg = build_mcp_config_json(client, http.as_deref(), tools);
            println!("{}", serde_json::to_string_pretty(&cfg)?);
            Ok(())
        }
        Command::Update {
            check,
            version,
            install_skill,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(updater::run_update(check, version, install_skill))
        }
        Command::Skill { action } => run_skill_cmd(action),
        Command::Retro {
            limit,
            json,
            prune,
            max_age_days,
            max_cache,
            max_runs,
        } => cmd_retro(limit, json, prune, max_age_days, max_cache, max_runs),
    }
}

fn spawn_background_update(runtime: &tokio::runtime::Runtime) {
    updater::init_notice_from_disk();
    drop(runtime.spawn(updater::watch_for_updates()));
}

fn doctor() -> Result<()> {
    println!("cua-hub {}", env!("CARGO_PKG_VERSION"));
    if let Ok(exe) = std::env::current_exe() {
        println!("exe: {}", exe.display());
    }
    println!("update: {}", updater::doctor_summary());
    println!("os: {} {}", std::env::consts::OS, std::env::consts::ARCH);

    match cua_io::primary_display_metrics() {
        Ok(c) => println!(
            "display: {}x{} @ ({},{}) scale {:.2} -- OK",
            c.width, c.height, c.origin.0, c.origin.1, c.scale_factor
        ),
        Err(e) => println!("display: FAILED ({e})"),
    }

    match cua_io::cursor_position() {
        Ok((x, y)) => println!("input: pointer at ({x},{y}) -- OK"),
        Err(e) => println!("input: FAILED ({e})"),
    }

    match std::env::var("ANTHROPIC_API_KEY") {
        Ok(k) if !k.is_empty() => {
            let masked = if k.len() > 8 {
                format!("{}...{}", &k[..4], &k[k.len() - 4..])
            } else {
                "****".into()
            };
            println!("api: ANTHROPIC_API_KEY set ({masked})");
        }
        _ => println!("api: ANTHROPIC_API_KEY missing -- vision engine unavailable"),
    }

    match std::env::var("OPENROUTER_API_KEY").or_else(|_| std::env::var("OPENAI_API_KEY")) {
        Ok(k) if !k.is_empty() => {
            let base = std::env::var("CUA_HUB_OPENAI_BASE_URL")
                .or_else(|_| std::env::var("OPENROUTER_BASE_URL"))
                .unwrap_or_else(|_| "https://api.openai.com/v1".into());
            let model = std::env::var("CUA_HUB_MODEL")
                .or_else(|_| std::env::var("OPENROUTER_MODEL"))
                .unwrap_or_else(|_| "gpt-4o-mini".into());
            println!("api: openai-compatible key set, base={base}, model={model}");
        }
        _ => println!("api: no OPENAI_API_KEY / OPENROUTER_API_KEY"),
    }

    let model = std::env::var("CUA_HUB_MODEL").unwrap_or_else(|_| "claude-sonnet-4-5".into());
    println!("model: {model}");

    use cua_router::Router as _;
    let decision = cua_router::RuleRouter::new().route("打开记事本输入 hello");
    println!(
        "router: sample task -> {} ({})",
        decision.kind.as_str(),
        decision.reason
    );
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
}

fn capture(output: &Path) -> Result<()> {
    let c = cua_io::capture_primary().context("capture failed")?;
    let png = cua_io::encode_png(&c.image)?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(output, png)?;
    println!("saved {} ({}x{})", output.display(), c.width, c.height);
    Ok(())
}

fn invoke_mcp_cli(tool: &str, args: serde_json::Value) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let res = runtime.block_on(mcp::call_tool_direct(tool, &args));
    println!("{}", serde_json::to_string_pretty(&res)?);
    if res["isError"].as_bool().unwrap_or(false) {
        bail!("{} failed", tool);
    }
    Ok(())
}

fn run_browser_ctl(action: BrowserCtlCmd) -> Result<()> {
    match action {
        BrowserCtlCmd::Open {
            session,
            transport,
            headed,
            start_url,
            cdp_url,
            profile_dir,
        } => invoke_mcp_cli(
            "browser_open",
            serde_json::json!({
                "session_id": session,
                "transport": transport,
                "headed": headed,
                "start_url": start_url,
                "cdp_url": cdp_url,
                "profile_dir": profile_dir.map(|p| p.to_string_lossy().to_string()),
            }),
        ),
        BrowserCtlCmd::Close { session } => invoke_mcp_cli(
            "browser_close",
            serde_json::json!({ "session_id": session }),
        ),
        BrowserCtlCmd::Navigate { session, url } => invoke_mcp_cli(
            "browser_navigate",
            serde_json::json!({ "session_id": session, "url": url }),
        ),
        BrowserCtlCmd::State { session } => invoke_mcp_cli(
            "browser_state",
            serde_json::json!({ "session_id": session }),
        ),
        BrowserCtlCmd::Click { session, selector } => invoke_mcp_cli(
            "browser_click",
            serde_json::json!({ "session_id": session, "selector": selector }),
        ),
        BrowserCtlCmd::Type {
            session,
            selector,
            text,
            secret_env,
        } => invoke_mcp_cli(
            "browser_type",
            serde_json::json!({
                "session_id": session,
                "selector": selector,
                "text": text,
                "secret_env": secret_env,
            }),
        ),
        BrowserCtlCmd::Console { session, limit } => invoke_mcp_cli(
            "browser_console",
            serde_json::json!({ "session_id": session, "limit": limit }),
        ),
        BrowserCtlCmd::Network { session, limit } => invoke_mcp_cli(
            "browser_network",
            serde_json::json!({ "session_id": session, "limit": limit }),
        ),
        BrowserCtlCmd::FillForm {
            session,
            fields_json,
            stop_on_error,
        } => {
            let fields: serde_json::Value =
                serde_json::from_str(&fields_json).context("parse --fields-json JSON array")?;
            invoke_mcp_cli(
                "browser_fill_form",
                serde_json::json!({
                    "session_id": session,
                    "fields": fields,
                    "stop_on_error": stop_on_error,
                }),
            )
        }
        BrowserCtlCmd::Extract {
            session,
            mode,
            limit,
        } => invoke_mcp_cli(
            "browser_extract",
            serde_json::json!({ "session_id": session, "mode": mode, "limit": limit }),
        ),
    }
}

fn parse_kv_pairs(items: &[String], flag: &str) -> Result<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let (k, v) = item
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("invalid {flag} `{item}`: expected key=value"))?;
        out.push((k.trim().to_string(), v.to_string()));
    }
    Ok(out)
}

fn run_skill_cmd(action: SkillCmd) -> Result<()> {
    match action {
        SkillCmd::Compile {
            name,
            run_dir,
            params,
        } => {
            let bindings = parse_kv_pairs(&params, "--param")?;
            let skill = skill_compiler::compile_from_steps_jsonl(&name, &run_dir, &bindings)?;
            let dir = skill_compiler::skills_dir();
            let path = skill_compiler::save_skill(&dir, &skill)?;
            println!(
                "compiled `{}` ({} steps, params={:?}) -> {}",
                skill.name,
                skill.steps.len(),
                skill.params,
                path.display()
            );
            Ok(())
        }
        SkillCmd::List => {
            let dir = skill_compiler::skills_dir();
            let names = skill_compiler::list_skills(&dir)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "dir": dir,
                    "skills": names,
                }))?
            );
            Ok(())
        }
        SkillCmd::Inspect { name } => {
            let dir = skill_compiler::skills_dir();
            let sk = skill_compiler::load_skill(&dir, &name)?;
            println!("{}", serde_json::to_string_pretty(&sk)?);
            Ok(())
        }
        SkillCmd::Delete { name } => {
            let dir = skill_compiler::skills_dir();
            let deleted = skill_compiler::delete_skill(&dir, &name)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "name": name,
                    "deleted": deleted,
                }))?
            );
            Ok(())
        }
        SkillCmd::Record {
            name,
            description,
            duration_secs,
            params,
            no_auto_param,
        } => {
            demo_recorder::ensure_resolver_registered();
            let bindings = parse_kv_pairs(&params, "--param")?;
            let status = cua_io::supervise::start_recording(Some(&name))?;
            eprintln!(
                "recording `{name}` (session={}) — perform your desktop actions now...",
                status.session_id.as_deref().unwrap_or("active")
            );
            if let Some(secs) = duration_secs {
                let start = std::time::Instant::now();
                while start.elapsed().as_secs() < secs && cua_io::recorder::is_recording() {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            } else {
                eprintln!(
                    "press Enter in this terminal (or Ctrl+Alt+R / [■ 停止] on bar) when done."
                );
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
            }
            let session = if cua_io::recorder::is_recording() {
                cua_io::supervise::stop_recording()?
            } else {
                cua_io::recorder::take_last_session()
                    .ok_or_else(|| anyhow::anyhow!("recording stopped with no session data"))?
            };
            let report = demo_recorder::compile_recorded_session(
                &session,
                Some(&name),
                &description,
                &bindings,
                !no_auto_param,
            )?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        SkillCmd::RecordStart { name } => {
            demo_recorder::ensure_resolver_registered();
            invoke_mcp_cli(
                "skill",
                serde_json::json!({
                    "action": "record_start",
                    "name": name,
                }),
            )
        }
        SkillCmd::RecordStatus => {
            demo_recorder::ensure_resolver_registered();
            invoke_mcp_cli("skill", serde_json::json!({ "action": "record_status" }))
        }
        SkillCmd::RecordStop {
            name,
            description,
            params,
            no_auto_param,
        } => {
            demo_recorder::ensure_resolver_registered();
            let bindings: serde_json::Map<String, serde_json::Value> =
                parse_kv_pairs(&params, "--param")?
                    .into_iter()
                    .map(|(k, v)| (k, serde_json::Value::String(v)))
                    .collect();
            invoke_mcp_cli(
                "skill",
                serde_json::json!({
                    "action": "record_stop",
                    "name": name,
                    "description": description,
                    "params": bindings,
                    "auto_parameterize": !no_auto_param,
                }),
            )
        }
        SkillCmd::Run {
            name,
            vars,
            dry_run,
            yes,
            allow_high,
        } => {
            let pairs = parse_kv_pairs(&vars, "--var")?;
            let map: std::collections::HashMap<String, String> = pairs.into_iter().collect();
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(skill_compiler::run_compiled_skill(
                &name, &map, dry_run, yes, allow_high,
            ))
        }
    }
}

fn run_desktop_ctl(action: DesktopCtlCmd) -> Result<()> {
    match action {
        DesktopCtlCmd::Windows { query } => {
            invoke_mcp_cli("list_windows", serde_json::json!({ "query": query }))
        }
        DesktopCtlCmd::Apps { query } => {
            invoke_mcp_cli("list_apps", serde_json::json!({ "query": query }))
        }
        DesktopCtlCmd::Launch { app } => {
            invoke_mcp_cli("launch_app", serde_json::json!({ "app": app }))
        }
        DesktopCtlCmd::Focus { window, id } => {
            let selector = resolve_focus_selector(window, id)?;
            invoke_mcp_cli("focus_window", serde_json::json!({ "window": selector }))
        }
        DesktopCtlCmd::ScreenInfo => invoke_mcp_cli("screen_info", serde_json::json!({})),
        DesktopCtlCmd::Click { x, y } => {
            invoke_mcp_cli("click", serde_json::json!({ "x": x, "y": y }))
        }
        DesktopCtlCmd::Type { text } => {
            invoke_mcp_cli("type_text", serde_json::json!({ "text": text }))
        }
        DesktopCtlCmd::Key { combo } => {
            invoke_mcp_cli("key", serde_json::json!({ "combo": combo }))
        }
        DesktopCtlCmd::ApproveApp {
            app,
            access,
            ttl_secs,
        } => {
            let tier = cua_core::security::AppAccessTier::parse(&access)?;
            let store = cua_core::security::AppApprovalStore::open_default();
            let policy = store.approve_with_policy(&app, tier, ttl_secs)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "app": app,
                    "access": policy.access,
                    "expires_at": policy.expires_at,
                    "path": store.path(),
                }))?
            );
            Ok(())
        }
        DesktopCtlCmd::RevokeApp { app } => {
            let store = cua_core::security::AppApprovalStore::open_default();
            store.revoke(&app)?;
            println!("revoked `{app}` in {}", store.path().display());
            Ok(())
        }
        DesktopCtlCmd::ListApprovedApps => {
            let store = cua_core::security::AppApprovalStore::open_default();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "path": store.path(),
                    "approved_apps": store.list()?,
                    "policies": store.list_policies()?,
                }))?
            );
            Ok(())
        }
        DesktopCtlCmd::DialogRule {
            action,
            id,
            app,
            title_contains,
            text_contains,
            combo,
            selector,
            ttl_secs,
        } => {
            let store = cua_core::security::DialogRuleStore::open_default();
            match action.trim().to_ascii_lowercase().as_str() {
                "list" => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "path": store.path(),
                            "rules": store.list()?,
                        }))?
                    );
                    Ok(())
                }
                "add" => {
                    let id = id.ok_or_else(|| anyhow::anyhow!("`add` requires `--id`"))?;
                    let app = app.ok_or_else(|| anyhow::anyhow!("`add` requires `--app`"))?;
                    let title_contains = title_contains
                        .ok_or_else(|| anyhow::anyhow!("`add` requires `--title-contains`"))?;
                    let auto_action = match (selector, combo) {
                        (Some(_), Some(_)) => {
                            anyhow::bail!("pass either `--combo` or `--selector`, not both")
                        }
                        (Some(sel), None) => {
                            cua_core::security::DialogAutoAction::ClickSelector { selector: sel }
                        }
                        (None, combo) => cua_core::security::DialogAutoAction::Key {
                            combo: combo.unwrap_or_else(|| "Return".to_string()),
                        },
                    };
                    let rule = store.add_rule(
                        &id,
                        &app,
                        &title_contains,
                        text_contains.as_deref(),
                        auto_action,
                        ttl_secs,
                    )?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "rule": rule,
                            "path": store.path(),
                        }))?
                    );
                    Ok(())
                }
                "remove" | "delete" | "rm" => {
                    let id = id.ok_or_else(|| anyhow::anyhow!("`remove` requires `--id`"))?;
                    let removed = store.remove_rule(&id)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "id": id,
                            "removed": removed,
                            "path": store.path(),
                        }))?
                    );
                    Ok(())
                }
                other => anyhow::bail!(
                    "unsupported dialog-rule action `{other}`; expected `list`, `add`, or `remove`"
                ),
            }
        }
        DesktopCtlCmd::Control {
            action,
            policy,
            motion,
            visual_cursor,
            visual_mode,
            auto_resume_ms,
            auto_release_after_action,
            show_bar,
        } => invoke_mcp_cli(
            "pointer_control",
            serde_json::json!({
                "action": action,
                "policy": policy,
                "motion": motion,
                "visual_cursor": visual_cursor,
                "visual_mode": visual_mode,
                "auto_resume_ms": auto_resume_ms,
                "auto_release_after_action": auto_release_after_action,
                "show_bar": show_bar,
            }),
        ),
    }
}

fn apply_cli_control_flags(
    control_policy: Option<&str>,
    pointer_motion: Option<&str>,
    visual_mode: Option<&str>,
    no_supervise: bool,
) -> Result<()> {
    let parsed_policy = match control_policy {
        Some(raw) => Some(cua_io::control::parse_policy(raw).ok_or_else(|| {
            anyhow::anyhow!(
                "invalid --control-policy `{raw}` (expected manual, auto_yield, or unrestricted)"
            )
        })?),
        None => None,
    };
    let parsed_motion = match pointer_motion {
        Some(raw) => Some(cua_io::control::parse_motion(raw).ok_or_else(|| {
            anyhow::anyhow!("invalid --pointer-motion `{raw}` (expected smooth or instant)")
        })?),
        None => None,
    };
    let parsed_visual_mode = match visual_mode {
        Some(raw) => Some(cua_io::control::parse_visual_mode(raw).ok_or_else(|| {
            anyhow::anyhow!(
                "invalid --visual-mode `{raw}` (expected ambient, cursor_only, border_only, or off)"
            )
        })?),
        None => None,
    };
    if parsed_policy.is_some() || parsed_motion.is_some() || parsed_visual_mode.is_some() {
        cua_io::control::update_prefs(
            |prefs| {
                if let Some(p) = parsed_policy {
                    prefs.policy = p;
                }
                if let Some(m) = parsed_motion {
                    if !prefs.motion_manual {
                        prefs.motion = m;
                    }
                }
                if let Some(vm) = parsed_visual_mode {
                    prefs.visual_mode = vm;
                    prefs.visual_cursor = vm != cua_io::control::VisualMode::Off;
                }
            },
            false,
        );
        cua_io::supervise::sync_policy_settings();
    }
    if no_supervise {
        cua_io::supervise::set_explicitly_disabled(true);
    }
    Ok(())
}

fn systemd_unit_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config/systemd/user/cua-hub.service")
}

fn tool_profile_str(profile: mcp::ToolProfile) -> &'static str {
    match profile {
        mcp::ToolProfile::Super => "super",
        mcp::ToolProfile::Core => "core",
        mcp::ToolProfile::All => "all",
    }
}

fn render_systemd_unit(exe: &Path, http: Option<&str>, tools: mcp::ToolProfile) -> String {
    let bind = http.unwrap_or("127.0.0.1:8765");
    format!(
        "[Unit]\n\
         Description=cua-hub MCP server (single instance)\n\
         After=graphical-session.target\n\n\
         [Service]\n\
         Type=simple\n\
         ExecStart={} serve --http {} --tools {}\n\
         Restart=on-failure\n\
         RestartSec=3\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        exe.display(),
        bind,
        tool_profile_str(tools)
    )
}

fn render_windows_powershell_setup(
    exe: &Path,
    http: Option<&str>,
    tools: mcp::ToolProfile,
) -> String {
    let bind = http.unwrap_or("127.0.0.1:8765");
    format!(
        "# Disable legacy duplicate cua-driver boot tasks if present:\n\
         Disable-ScheduledTask -TaskName 'cua-driver-serve' -ErrorAction SilentlyContinue\n\
         Disable-ScheduledTask -TaskName 'DSH-CuaDriver-Daemon' -ErrorAction SilentlyContinue\n\n\
         # Register single cua-hub HTTP MCP task:\n\
         $action = New-ScheduledTaskAction -Execute '{}' -Argument 'serve --http {} --tools {}'\n\
         $trigger = New-ScheduledTaskTrigger -AtLogOn\n\
         Register-ScheduledTask -TaskName 'cua-hub-serve' -Action $action -Trigger $trigger -Force\n",
        exe.display(),
        bind,
        tool_profile_str(tools)
    )
}

fn run_autostart(action: AutostartCmd) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cua-hub"));
    match action {
        AutostartCmd::Status => {
            let unit = systemd_unit_path();
            println!(
                "systemd_user_unit: {} (exists={})",
                unit.display(),
                unit.exists()
            );
            println!("legacy_windows_duplicates: check/disable `cua-driver-serve` & `DSH-CuaDriver-Daemon` via `cua-hub autostart render-template --target powershell`");
            Ok(())
        }
        AutostartCmd::Install { http, tools } => {
            if cfg!(target_os = "linux") {
                let unit_path = systemd_unit_path();
                if let Some(parent) = unit_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let unit = render_systemd_unit(&exe, http.as_deref(), tools);
                std::fs::write(&unit_path, unit)?;
                println!("wrote {}", unit_path.display());
                println!("enable with: systemctl --user enable --now cua-hub.service");
            } else {
                println!(
                    "{}",
                    render_windows_powershell_setup(&exe, http.as_deref(), tools)
                );
            }
            Ok(())
        }
        AutostartCmd::Uninstall => {
            let unit_path = systemd_unit_path();
            if unit_path.exists() {
                std::fs::remove_file(&unit_path)?;
                println!("removed {}", unit_path.display());
            } else {
                println!("no systemd user unit at {}", unit_path.display());
            }
            Ok(())
        }
        AutostartCmd::RenderTemplate {
            target,
            http,
            tools,
        } => {
            let use_ps = match target.to_ascii_lowercase().as_str() {
                "powershell" | "windows" => true,
                "systemd" | "linux" => false,
                _ => cfg!(windows),
            };
            if use_ps {
                println!(
                    "{}",
                    render_windows_powershell_setup(&exe, http.as_deref(), tools)
                );
            } else {
                println!("{}", render_systemd_unit(&exe, http.as_deref(), tools));
            }
            Ok(())
        }
    }
}

fn build_mcp_config_json(
    client: McpClientArg,
    http: Option<&str>,
    tools: mcp::ToolProfile,
) -> serde_json::Value {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "cua-hub".into());
    let server_entry = match http {
        Some(url) => serde_json::json!({
            "url": url,
            "headers": {
                "Authorization": "Bearer ${CUA_HUB_MCP_TOKEN}"
            }
        }),
        None => serde_json::json!({
            "command": exe,
            "args": ["serve", "--tools", tool_profile_str(tools)],
        }),
    };
    match client {
        McpClientArg::Codex => serde_json::json!({
            "mcp_servers": {
                "cua-hub": server_entry
            }
        }),
        McpClientArg::Json
        | McpClientArg::ClaudeDesktop
        | McpClientArg::ClaudeCode
        | McpClientArg::Cursor
        | McpClientArg::Antigravity => serde_json::json!({
            "mcpServers": {
                "cua-hub": server_entry
            }
        }),
    }
}

fn percentile_ms(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((pct / 100.0) * (sorted.len().saturating_sub(1) as f64)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn bench_workload(name: &str, rounds: usize, mut f: impl FnMut()) -> serde_json::Value {
    let n = rounds.max(1);
    let mut samples_ms = Vec::with_capacity(n);
    for _ in 0..n {
        let t0 = std::time::Instant::now();
        f();
        samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = percentile_ms(&samples_ms, 50.0);
    let p95 = percentile_ms(&samples_ms, 95.0);
    let max = *samples_ms.last().unwrap_or(&0.0);
    serde_json::json!({
        "workload": name,
        "rounds": n,
        "p50_ms": (p50 * 1000.0).round() / 1000.0,
        "p95_ms": (p95 * 1000.0).round() / 1000.0,
        "max_ms": (max * 1000.0).round() / 1000.0,
    })
}

fn cmd_bench(rounds: usize, json_out: bool) -> Result<()> {
    use cua_router::{Router as _, RuleRouter};

    let router = RuleRouter::new();
    let r_route = bench_workload("router_route", rounds, || {
        let _ = router.route("打开记事本输入 hello 并点击保存");
    });

    let r_elements = bench_workload("elements_observe_diff", rounds, || {
        let mut snap = cua_engine_access::UiSnapshot {
            nodes: (0..40)
                .map(|i| cua_engine_access::UiNode {
                    index: i,
                    depth: 1,
                    control_type: "Button".into(),
                    name: format!("Btn {i}"),
                    automation_id: format!("id_{i}"),
                    rect: (i as i32 * 20, 10, 60, 28),
                    signature: format!("/0:Window/{i}:Button#id_{i}"),
                    value: String::new(),
                    actions: vec!["Invoke".into()],
                    focused: i == 0,
                    selected: false,
                    checked: None,
                })
                .collect(),
            truncated: false,
            unreadable: Vec::new(),
        };
        let _ = elements::observe_group(
            77_001,
            vec![elements::TreePart {
                window_id: 77_001,
                title: "BenchWindow".into(),
                related: false,
                snapshot: &mut snap,
            }],
            false,
        );
    });

    let r_timings = bench_workload("step_timings_serde", rounds, || {
        let t = cua_core::state::StepTimings {
            resolve_ms: 4,
            capture_ms: 5,
            inject_ms: 12,
            settle_ms: 15,
            verify_ms: 2,
        };
        let s = t.to_json_string();
        let _: cua_core::state::StepTimings = serde_json::from_str(&s).unwrap_or_default();
    });

    let results = vec![r_route, r_elements, r_timings];
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "rounds": rounds.max(1),
                "benchmarks": results,
            }))?
        );
    } else {
        println!(
            "CUA-Hub Offline Hot-Path Benchmark ({} rounds)\n{:<24} {:>10} {:>10} {:>10}",
            rounds.max(1),
            "WORKLOAD",
            "p50 (ms)",
            "p95 (ms)",
            "max (ms)"
        );
        println!("{}", "-".repeat(58));
        for row in &results {
            println!(
                "{:<24} {:>10.3} {:>10.3} {:>10.3}",
                row["workload"].as_str().unwrap_or(""),
                row["p50_ms"].as_f64().unwrap_or(0.0),
                row["p95_ms"].as_f64().unwrap_or(0.0),
                row["max_ms"].as_f64().unwrap_or(0.0),
            );
        }
    }
    Ok(())
}

fn cmd_retro(
    limit: usize,
    json_out: bool,
    prune: bool,
    max_age_days: u32,
    max_cache: usize,
    max_runs: usize,
) -> Result<()> {
    let db_path = cua_core::state::default_db_path();
    let db = cua_core::state::open_at(&db_path)
        .with_context(|| format!("open state db at {}", db_path.display()))?;
    let report = db.retro_report(limit).context("build retro report")?;
    let pruned = if prune {
        Some(
            db.prune_stale(max_age_days, max_cache, max_runs)
                .context("prune stale state")?,
        )
    } else {
        None
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "db_path": db_path.display().to_string(),
                "llm_tokens": 0,
                "report": report,
                "pruned": pruned,
            }))?
        );
        return Ok(());
    }

    println!(
        "CUA-Hub Retrospective (0 LLM tokens) — {} runs analyzed (ok={} failed={} paused={})",
        report.runs_analyzed, report.succeeded, report.failed, report.paused
    );
    println!(
        "Steps: total={} unchanged={} failed={} avg_latency={}ms",
        report.total_steps, report.unchanged_steps, report.failed_steps, report.avg_step_ms
    );
    if !report.slow_steps.is_empty() {
        println!("\nLatency hotspots:");
        for s in &report.slow_steps {
            println!(
                "  - {} {}  avg={}ms max={}ms (resolve={}ms settle={}ms inject={}ms, n={})",
                s.action_type,
                s.target_desc,
                s.avg_total_ms,
                s.max_total_ms,
                s.avg_resolve_ms,
                s.avg_settle_ms,
                s.avg_inject_ms,
                s.samples
            );
        }
    }
    if !report.fragile_targets.is_empty() {
        println!("\nFragile targets:");
        for f in &report.fragile_targets {
            println!(
                "  - {} {}  bad={}/{} [{}]",
                f.action_type,
                f.target_desc,
                f.unchanged_or_failed,
                f.total,
                f.error_codes.join(", ")
            );
        }
    }
    if !report.repeated_goals.is_empty() {
        println!("\nRepeated goals (micro-skill candidates):");
        for g in &report.repeated_goals {
            println!(
                "  - {:?}  runs={} success={}%",
                g.goal, g.count, g.success_rate_pct
            );
        }
    }
    if !report.suggestions.is_empty() {
        println!("\nSuggestions:");
        for tip in &report.suggestions {
            println!("  * {tip}");
        }
    }
    if let Some(p) = pruned {
        println!(
            "\nPruned (age>{max_age_days}d, cache<={max_cache}, runs<={max_runs}): element_cache={} runs={} run_steps={}",
            p.element_cache_deleted, p.runs_deleted, p.run_steps_deleted
        );
    }
    Ok(())
}

/// Merge repeated `--allow-prefix` CLI values with `CUA_HUB_ALLOW_PREFIXES`,
/// validating every entry through `cua_core::policy::parse_allow_prefixes`.
fn merge_allow_prefixes(cli: Vec<String>) -> Vec<String> {
    let mut out = cua_core::policy::allow_prefixes_from_env();
    for raw in cli {
        out.extend(cua_core::policy::parse_allow_prefixes(&raw));
    }
    out
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn mcp_config_builds_stdio_with_tools_profile_and_http_variants() {
        let stdio =
            build_mcp_config_json(McpClientArg::ClaudeDesktop, None, mcp::ToolProfile::Core);
        assert_eq!(
            stdio["mcpServers"]["cua-hub"]["args"],
            serde_json::json!(["serve", "--tools", "core"])
        );

        let http = build_mcp_config_json(
            McpClientArg::Codex,
            Some("http://127.0.0.1:8765/mcp"),
            mcp::ToolProfile::All,
        );
        assert_eq!(
            http["mcp_servers"]["cua-hub"]["url"],
            "http://127.0.0.1:8765/mcp"
        );
    }

    #[test]
    fn autostart_templates_include_tools_profile_and_duplicate_cleanup() {
        let unit = render_systemd_unit(
            Path::new("/usr/local/bin/cua-hub"),
            None,
            mcp::ToolProfile::Core,
        );
        assert!(unit.contains("--tools core"));

        let ps = render_windows_powershell_setup(
            Path::new("C:\\cua-hub.exe"),
            Some("127.0.0.1:8765"),
            mcp::ToolProfile::All,
        );
        assert!(ps.contains("cua-driver-serve"));
        assert!(ps.contains("DSH-CuaDriver-Daemon"));
        assert!(ps.contains("cua-hub-serve"));
    }

    #[test]
    fn bench_percentile_ms_computes_p50_p95_max() {
        let samples: Vec<f64> = (1..=100).map(|i| i as f64).collect();
        assert!((percentile_ms(&samples, 50.0) - 50.0).abs() < 1.5);
        assert!((percentile_ms(&samples, 95.0) - 95.0).abs() < 1.5);
        assert!((percentile_ms(&samples, 100.0) - 100.0).abs() < 0.01);
        assert_eq!(percentile_ms(&[], 50.0), 0.0);
    }

    #[test]
    fn desktop_ctl_focus_supports_positional_id_flag_and_rejects_conflicts() {
        use clap::Parser;

        // Positional numeric id or title selector still works.
        let cli = Cli::try_parse_from(["cua-hub", "desktop-ctl", "focus", "123456"])
            .expect("positional window id must parse");
        match cli.command {
            Command::DesktopCtl {
                action: DesktopCtlCmd::Focus { window, id },
            } => {
                assert_eq!(window.as_deref(), Some("123456"));
                assert!(id.is_none());
                assert_eq!(resolve_focus_selector(window, id).unwrap(), "123456");
            }
            _ => panic!("expected DesktopCtl::Focus"),
        }

        // `--id` and `--hwnd` flag forms parse cleanly and resolve.
        for flag in ["--id", "--hwnd"] {
            let cli = Cli::try_parse_from(["cua-hub", "desktop-ctl", "focus", flag, "5506974"])
                .expect("flag form must parse");
            match cli.command {
                Command::DesktopCtl {
                    action: DesktopCtlCmd::Focus { window, id },
                } => {
                    assert!(window.is_none());
                    assert_eq!(resolve_focus_selector(window, id).unwrap(), "5506974");
                }
                _ => panic!("expected DesktopCtl::Focus"),
            }
        }

        // Passing neither parses at clap layer (thanks to conflicts_with only) but
        // resolve_focus_selector rejects with a helpful message; both-set fails in clap.
        let bare = Cli::try_parse_from(["cua-hub", "desktop-ctl", "focus"]).unwrap();
        match bare.command {
            Command::DesktopCtl {
                action:
                    DesktopCtlCmd::Focus {
                        window: w_none,
                        id: i_none,
                    },
            } => assert!(resolve_focus_selector(w_none, i_none).is_err()),
            _ => panic!("expected DesktopCtl::Focus"),
        }
        assert!(
            Cli::try_parse_from(["cua-hub", "desktop-ctl", "focus", "123", "--id", "456"]).is_err()
        );
        assert!(resolve_focus_selector(None, Some("  ".into())).is_err());
        assert!(default_log_filter()
            .parse::<tracing_subscriber::EnvFilter>()
            .is_ok());
    }
}
