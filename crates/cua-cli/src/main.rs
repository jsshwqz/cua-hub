#![recursion_limit = "256"]

mod console;
mod elements;
mod jobs;
mod mcp;
mod observations;
mod orchestrator;
mod pointer;
mod replay;
mod runner;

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
        #[arg(long)]
        supervise: bool,
    },
}

fn main() -> Result<()> {
    // One physical-pixel coordinate space for capture, accessibility and input.
    cua_io::make_dpi_aware();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "cua_hub=info,warn".into()),
        )
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Doctor => doctor(),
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
            browser_headed,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let report = runtime.block_on(runner::run_task(RunOptions {
                task,
                max_steps,
                yes,
                allow_high,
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
            max_steps,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let report = runtime.block_on(replay::replay(replay::ReplayOptions {
                dir,
                dry_run,
                yes,
                allow_high,
                max_steps,
                approver: None,
            }))?;
            println!("{}", report.summary());
            Ok(())
        }
        Command::Console { bind } => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(console::serve(&bind))
        }
        Command::Serve { http, supervise } => {
            // Mount the control bar for the whole server lifetime when asked:
            // standby between tasks, every supervised task attaches to it.
            if supervise {
                let _bar = cua_io::supervise::ensure(true, "", 0);
            }
            let runtime = tokio::runtime::Runtime::new()?;
            match http {
                Some(bind) => runtime.block_on(mcp::serve_http(&bind)),
                None => runtime.block_on(mcp::serve()),
            }
        }
    }
}

fn doctor() -> Result<()> {
    println!("cua-hub {}", env!("CARGO_PKG_VERSION"));
    println!("os: {} {}", std::env::consts::OS, std::env::consts::ARCH);

    match cua_io::capture_primary() {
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
