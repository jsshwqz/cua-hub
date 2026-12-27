//! Shared task runner used by the CLI and the MCP server.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use cua_core::state::{self, RunRow, StateDb};
use cua_core::{Action, Engine, EngineKind, StepRecord};
use cua_engine_code::CodeEngine;
use cua_engine_vision::{
    AnthropicConfig, GeminiConfig, GeminiVisionEngine, OpenAiConfig, OpenAiVisionEngine,
    VisionEngine,
};
use cua_router::{Router, RuleRouter};
use tracing::{info, warn};

/// Async approval hook for actions that need a decision (used by MCP elicitation).
///
/// The shape lives in `cua_core::policy` now because the browser engine runs its own
/// loop and has to ask through the same channel; keeping it here would have meant two
/// gates disagreeing about what `yes` buys.
pub type Approver = cua_core::policy::Approver;

#[cfg(test)]
pub async fn confirm(
    action: &Action,
    yes: bool,
    allow_high: bool,
    approver: Option<&Approver>,
) -> Result<bool> {
    confirm_with_prefixes(action, yes, allow_high, &[], approver).await
}

pub async fn confirm_with_prefixes(
    action: &Action,
    yes: bool,
    allow_high: bool,
    allow_prefixes: &[String],
    approver: Option<&Approver>,
) -> Result<bool> {
    // Only stated commands (never ones recovered from model reasoning) may
    // satisfy a named prefix pre-approval.
    let command = match action {
        Action::RunCommand {
            command,
            from_reasoning: false,
            ..
        } => Some(command.as_str()),
        _ => None,
    };
    cua_core::policy::confirm_with_prefixes(
        action.risk(),
        command,
        &describe(action),
        yes,
        allow_high,
        allow_prefixes,
        approver,
    )
    .await?;
    Ok(true)
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum EngineArg {
    Vision,
    Access,
    Browser,
    Code,
}

impl From<EngineArg> for EngineKind {
    fn from(v: EngineArg) -> Self {
        match v {
            EngineArg::Vision => EngineKind::Vision,
            EngineArg::Access => EngineKind::Access,
            EngineArg::Browser => EngineKind::Browser,
            EngineArg::Code => EngineKind::Code,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum ProviderArg {
    /// Anthropic if its key is set, otherwise OpenAI-compatible or Gemini.
    Auto,
    /// Anthropic Computer Use (native `computer_20260801` / `computer_20250124`).
    Anthropic,
    /// OpenAI / OpenRouter / Ollama / vLLM (Chat Completions or Responses API).
    Openai,
    /// Google Gemini GA `computer_use` (`GEMINI_API_KEY` / `GOOGLE_API_KEY`).
    Gemini,
}

#[derive(Clone)]
pub struct RunOptions {
    pub task: String,
    pub max_steps: u32,
    /// Skip confirmation for medium-risk actions.
    pub yes: bool,
    /// Permit high-risk actions (destructive commands); never implied by `yes`.
    pub allow_high: bool,
    /// Named command prefixes pre-approved without setting blunt `allow_high`.
    pub allow_prefixes: Vec<String>,
    pub dry_run: bool,
    pub engine: Option<EngineKind>,
    pub provider: ProviderArg,
    pub model: Option<String>,
    pub max_edge: u32,
    pub run_dir: Option<PathBuf>,
    pub settle_ms: u64,
    pub ui_tree: bool,
    /// Attach the unified element registry (perception access+OCR merge) to
    /// each vision step. Registry numbers are for reading only — actions
    /// still address controls via window_state element indexes or targets.
    pub ui_elements: bool,
    /// Supervision mode: interactive control bar + human takeover, all on.
    /// The bar is clickable/draggable, hidden from screen captures, and the
    /// takeover hooks pause the agent on genuine human input. Off = pure
    /// background: no window, no hooks.
    pub supervise: bool,
    /// Show the browser window instead of headless mode.
    pub browser_headed: bool,
    /// Optional async approval hook used instead of `allow_high` when a
    /// high-risk action appears (MCP stdio wires this to elicitation).
    pub approver: Option<Approver>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            task: String::new(),
            max_steps: 20,
            yes: false,
            allow_high: false,
            allow_prefixes: Vec::new(),
            dry_run: false,
            engine: None,
            provider: ProviderArg::Auto,
            model: None,
            max_edge: 1568,
            run_dir: None,
            settle_ms: 150,
            ui_tree: false,
            ui_elements: false,
            supervise: true,
            browser_headed: false,
            approver: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Completed(String),
    Failed(String),
    StepLimit,
    /// Planned action already described as text.
    DryRun(String),
    /// Paused awaiting human intervention (CAPTCHA, login, 2FA, payment, or `call_user`).
    PausedForHuman {
        reason: String,
        prompt: String,
    },
}

#[derive(Debug)]
pub struct RunReport {
    pub outcome: Outcome,
    pub run_dir: PathBuf,
    pub steps: usize,
    pub ledger: cua_core::RuntimeLedger,
}

impl RunReport {
    pub fn summary(&self) -> String {
        match &self.outcome {
            Outcome::Completed(s) => format!("completed: {s}"),
            Outcome::Failed(s) => format!("failed: {s}"),
            Outcome::StepLimit => format!("stopped after {} steps", self.steps),
            Outcome::DryRun(planned) => format!("dry-run planned: {planned}"),
            Outcome::PausedForHuman { reason, prompt } => {
                format!("paused_human: {reason} ({prompt})")
            }
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self.outcome, Outcome::Completed(_) | Outcome::DryRun(_))
    }
}

/// Execute a zero-LLM instant macro (`UPG-10`) through `cua_core::policy::confirm`
/// and `cua_io::supervise::check_agent_control()`, writing each step (with
/// five-stage `StepTimings`) to `steps.jsonl` and `state.db`, without invoking
/// any LLM or first-round screenshot.
async fn run_instant_macro_with<F>(
    opts: &RunOptions,
    instant: cua_router::InstantMacro,
    resolve_ms: u64,
    state_db: Option<&StateDb>,
    mut executor: F,
) -> Result<RunReport>
where
    F: FnMut(&Action) -> cua_core::Result<()>,
{
    let run_dir = prepare_run_dir(opts.run_dir.as_deref(), default_run_dir)?;
    let log_path = run_dir.join("steps.jsonl");
    let mut log_file = std::fs::File::create(&log_path)?;
    let mut history: Vec<StepRecord> = Vec::new();
    let task_start = std::time::Instant::now();
    let mut blocked_actions: u32 = 0;

    let run_id = run_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let started_at = chrono::Utc::now().to_rfc3339();
    if let Some(db) = state_db {
        let run_row = RunRow {
            run_id: run_id.clone(),
            goal: opts.task.clone(),
            status: "running".to_string(),
            entry_point: "run_task".to_string(),
            engine: "instant_macro".to_string(),
            pause_reason: None,
            token_usage: 0,
            started_at: started_at.clone(),
            ended_at: None,
            final_verdict: None,
            summary: None,
            step_count: 0,
        };
        if let Err(e) = db.upsert_run(&run_row) {
            warn!(error = %e, "failed to persist instant_macro run start to state db");
        }
    }

    let mut outcome = Outcome::Completed(format!(
        "instant_macro:{} ({} action(s), 0 LLM calls)",
        instant.name,
        instant.actions.len()
    ));

    for (idx, action) in instant.actions.into_iter().enumerate() {
        let mut step_timings = state::StepTimings {
            resolve_ms: if idx == 0 { resolve_ms } else { 0 },
            ..Default::default()
        };
        let mut record = StepRecord::new(idx as u32, action.clone());
        eprintln!(
            "[instant:{idx:02}] {} {}",
            action.risk().as_str(),
            describe(&action)
        );

        if opts.dry_run {
            record.note = Some(format!("dry_run instant_macro[{}]", instant.name));
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                "dry_run",
                None,
                Some(&step_timings),
            );
            history.push(record);
            outcome = Outcome::DryRun(format!(
                "instant_macro[{}]: {}",
                instant.name,
                describe(&action)
            ));
            break;
        }

        // Gate 1: Safety policy confirmation (never bypassed by instant macros).
        if let Err(e) = confirm_with_prefixes(
            &action,
            opts.yes,
            opts.allow_high,
            &opts.allow_prefixes,
            opts.approver.as_ref(),
        )
        .await
        {
            blocked_actions += 1;
            record.note = Some(format!("declined: {e}"));
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                "declined",
                None,
                Some(&step_timings),
            );
            history.push(record);
            outcome = Outcome::Failed(format!("action declined by policy: {e}"));
            break;
        }

        // Gate 2: Human takeover / control lease check.
        if let Err(e) = cua_io::supervise::check_agent_control() {
            blocked_actions += 1;
            record.note = Some(format!("blocked: {e}"));
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                "blocked",
                None,
                Some(&step_timings),
            );
            history.push(record);
            outcome = Outcome::Failed(format!("blocked by human control lease: {e}"));
            break;
        }

        let inject_start = std::time::Instant::now();
        let exec_res = executor(&action);
        step_timings.inject_ms = inject_start.elapsed().as_millis() as u64;

        let verdict = match &exec_res {
            Ok(()) => {
                record.note = Some(format!("executed (instant_macro:{})", instant.name));
                "executed"
            }
            Err(e) => {
                record.note = Some(format!("error: {e}"));
                "error"
            }
        };
        write_record(&mut log_file, &record)?;
        persist_step_to_db(
            state_db,
            &run_id,
            &record,
            verdict,
            None,
            Some(&step_timings),
        );
        history.push(record);

        if let Err(e) = exec_res {
            outcome = Outcome::Failed(format!("instant_macro {} failed: {e}", instant.name));
            break;
        }
    }

    let ended_at = chrono::Utc::now().to_rfc3339();
    let ledger = cua_core::RuntimeLedger {
        started_at: started_at.clone(),
        ended_at: ended_at.clone(),
        duration_ms: task_start.elapsed().as_millis() as u64,
        token_usage: Default::default(),
        blocked_actions,
        human_pauses: 0,
        healed_elements: 0,
    };

    if let Some(db) = state_db {
        let (status, verdict, summary) = match &outcome {
            Outcome::Completed(s) => ("completed", Some(s.as_str()), s.clone()),
            Outcome::Failed(s) => ("failed", Some(s.as_str()), s.clone()),
            Outcome::DryRun(s) => ("dry_run", Some(s.as_str()), s.clone()),
            Outcome::StepLimit => ("step_limit", None, "step limit reached".to_string()),
            Outcome::PausedForHuman { reason, prompt } => (
                "paused",
                Some(reason.as_str()),
                format!("{reason}: {prompt}"),
            ),
        };
        if let Err(e) = db.finish_run(
            &run_id,
            status,
            verdict,
            Some(&summary),
            history.len() as i64,
            &ended_at,
        ) {
            warn!(error = %e, "failed to persist instant_macro run finish to state db");
        }
    }

    let report = RunReport {
        outcome,
        run_dir: run_dir.clone(),
        steps: history.len(),
        ledger,
    };
    std::fs::write(
        run_dir.join("outcome.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "task": opts.task,
            "outcome": report.summary(),
            "steps": report.steps,
            "token_usage": serde_json::Value::Null,
            "ledger": report.ledger,
        }))?,
    )?;
    Ok(report)
}

pub async fn run_task(opts: RunOptions) -> Result<RunReport> {
    // UPG-10: Zero-LLM instant macro fast path before first screenshot / LLM request.
    if opts.engine.is_none() || matches!(opts.engine, Some(EngineKind::Vision | EngineKind::Access))
    {
        let macro_start = std::time::Instant::now();
        if let Some(instant) = cua_router::try_instant_macro(&opts.task) {
            let resolve_ms = macro_start.elapsed().as_millis() as u64;
            info!(
                macro_name = instant.name,
                actions = instant.actions.len(),
                "matched zero-LLM instant macro"
            );
            return run_instant_macro_with(
                &opts,
                instant,
                resolve_ms,
                state::global_db(),
                |action| cua_io::apply(action, 1.0),
            )
            .await;
        }
    }

    let decision = match opts.engine {
        Some(kind) => RuleRouter::forced(kind).route(&opts.task),
        None => RuleRouter::new().route(&opts.task),
    };
    info!(
        engine = decision.kind.as_str(),
        reason = %decision.reason,
        "routing task"
    );
    if decision.kind == EngineKind::Access {
        warn!(
            requested = decision.kind.as_str(),
            "engine not implemented yet; falling back to vision"
        );
    }

    // Browser tasks run in their own CDP session and action space -- and now carry
    // the same switches, because a gate that only guards the single-action path is a
    // gate with a door in it.
    if decision.kind == EngineKind::Browser {
        let report = cua_engine_browser::run_task(cua_engine_browser::BrowserRunOptions {
            task: opts.task.clone(),
            max_steps: opts.max_steps,
            dry_run: opts.dry_run,
            model: opts.model.clone(),
            headed: opts.browser_headed,
            start_url: None,
            run_dir: opts.run_dir.clone(),
            screenshot_quality: 70,
            max_tokens: None,
            indicate_mouse: None,
            pointer: Some(crate::pointer::pointer_mover()),
            yes: opts.yes,
            allow_high: opts.allow_high,
            approver: opts.approver.clone(),
            timeout: None,
            cancel: None,
            ..Default::default()
        })
        .await?;
        let outcome = match report.outcome {
            cua_engine_browser::BrowserOutcome::Completed(s) => Outcome::Completed(s),
            cua_engine_browser::BrowserOutcome::Failed(s) => Outcome::Failed(s),
            cua_engine_browser::BrowserOutcome::StepLimit => Outcome::StepLimit,
            cua_engine_browser::BrowserOutcome::DryRun(s) => Outcome::DryRun(s),
            cua_engine_browser::BrowserOutcome::PausedForHuman { reason, prompt } => {
                Outcome::PausedForHuman { reason, prompt }
            }
        };
        return Ok(RunReport {
            outcome,
            run_dir: report.run_dir,
            steps: report.steps,
            ledger: report.ledger,
        });
    }

    let provider = resolve_provider(opts.provider)?;
    let (want_ui_tree, want_ui_elements) =
        effective_ui_flags(decision.kind, opts.ui_tree, opts.ui_elements);
    let mut engine = build_engine(decision.kind, provider, opts.model.clone())?;
    let vision_engine = engine.kind() == EngineKind::Vision;

    if opts.dry_run {
        eprintln!("[dry-run] max_steps={}", opts.max_steps);
    }

    let run_dir = prepare_run_dir(opts.run_dir.as_deref(), default_run_dir)?;
    let log_path = run_dir.join("steps.jsonl");
    let mut log_file = std::fs::File::create(&log_path)?;
    let mut history: Vec<StepRecord> = Vec::new();
    let mut outcome = Outcome::StepLimit;
    let task_start = std::time::Instant::now();
    let mut blocked_actions: u32 = 0;
    let mut human_pauses: u32 = 0;

    let run_id = run_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let state_db = state::global_db();
    let started_at = chrono::Utc::now().to_rfc3339();
    if let Some(db) = state_db {
        let run_row = RunRow {
            run_id: run_id.clone(),
            goal: opts.task.clone(),
            status: "running".to_string(),
            entry_point: "run_task".to_string(),
            engine: decision.kind.as_str().to_string(),
            pause_reason: None,
            token_usage: 0,
            started_at: started_at.clone(),
            ended_at: None,
            final_verdict: None,
            summary: None,
            step_count: 0,
        };
        if let Err(e) = db.upsert_run(&run_row) {
            warn!(error = %e, "failed to persist run start to state db");
        }
    }

    // D1 bottom line: a previous run that was killed mid-hold can leave a key
    // or mouse button logically down. Sweep leaked holds before this task
    // touches anything — the 60ms leak window leaves live human taps alone.
    let sweep = cua_io::hold::release_stuck();
    if !sweep.is_clean() {
        tracing::warn!(report = %sweep.summary(), "released leaked input holds from an earlier run");
    }

    // Supervision mode: one interactive control bar + human takeover. The bar
    // is a process-level singleton (it persists across tasks in serve mode);
    // each supervised task attaches via begin_task, unsupervised ones run
    // pure-background with no gating at all.
    let sup = if opts.supervise && !opts.dry_run {
        cua_io::supervise::ensure(true, &opts.task, opts.max_steps as usize)
    } else {
        None
    };

    let mut cached_next_frame: Option<(cua_io::Frame, u64)> = None;
    let mut pending_zoom_obs: Option<cua_core::Observation> = None;
    let mut consecutive_snapshot_errors: u32 = 0;
    const MAX_SNAPSHOT_ERRORS: u32 = 5;
    for index in 0..opts.max_steps {
        if let Some(sup) = &sup {
            // ✕ pressed: the runner winds down gracefully (audit trail still
            // written) instead of taking another step.
            if sup.quit_requested() {
                outcome = Outcome::Failed("ended by user (控制条 ✕)".into());
                break;
            }
            // A paused human holds the agent here before it touches anything;
            // a Ctrl+Alt+X stop winds the run down instead.
            if !sup.wait_gate() {
                outcome = Outcome::Failed("stopped by human takeover (Ctrl+Alt+X)".into());
                break;
            }
            sup.update(
                index as usize,
                opts.max_steps as usize,
                "感知屏幕 / 请求模型",
            );
        }
        let mut step_timings = state::StepTimings::default();
        let capture_start = std::time::Instant::now();
        let zoomed_turn = pending_zoom_obs.take();
        let (frame, step_before_hash, shot_path_str) = if vision_engine && zoomed_turn.is_none() {
            let pair = match cached_next_frame.take() {
                Some(pair) => {
                    consecutive_snapshot_errors = 0;
                    Some(pair)
                }
                None => loop {
                    match cua_io::observe_with_hash(opts.max_edge, 80, false) {
                        Ok(pair) => {
                            consecutive_snapshot_errors = 0;
                            break Some(pair);
                        }
                        Err(e) => {
                            consecutive_snapshot_errors += 1;
                            warn!(
                                error = %e,
                                attempt = consecutive_snapshot_errors,
                                max = MAX_SNAPSHOT_ERRORS,
                                "snapshot capture failed"
                            );
                            if consecutive_snapshot_errors >= MAX_SNAPSHOT_ERRORS {
                                outcome = Outcome::Failed(format!(
                                    "snapshot capture failed {MAX_SNAPSHOT_ERRORS} times in a row: {e}"
                                ));
                                break None;
                            }
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                    }
                },
            };
            let Some((frame, hash)) = pair else {
                break;
            };
            let shot_path = run_dir.join(format!("step-{index:02}.jpg"));
            std::fs::write(&shot_path, &frame.observation.image)?;
            let shot_str = shot_path.to_string_lossy().into_owned();
            (Some(frame), Some(hash), Some(shot_str))
        } else {
            (None, None, None)
        };
        let mut observation = zoomed_turn.unwrap_or_else(|| {
            frame
                .as_ref()
                .map(|f| f.observation.clone())
                .unwrap_or_else(cua_core::Observation::empty)
        });
        if want_ui_tree && vision_engine {
            // Depth 1 keeps the per-step COM cost under a second; deeper trees
            // are available through `cua-hub tree` for debugging.
            match cua_engine_access::snapshot(60, 1) {
                Ok(snap) => observation.ui_tree = Some(snap.to_text()),
                Err(e) => tracing::warn!(error = %e, "ui tree snapshot failed"),
            }
        }
        if want_ui_elements && vision_engine {
            // Reuse the frame this step already captured — OCR and the tree
            // walk read the same pixels the model is about to see, while UIA
            // and window rects normalize against physical screen pixels.
            let physical_size = frame.as_ref().map(|f| f.physical);
            match build_elements_text(&observation, physical_size) {
                Ok(text) if !text.is_empty() => {
                    observation.ui_elements = Some(text.clone());
                    // Artifact for audit: the unification review's cross-check
                    // (window_state vs registry, same process) reads this file.
                    if let Some(run_dir) = &opts.run_dir {
                        let path = run_dir.join(format!("elements-step-{index:02}.txt"));
                        if let Err(e) = std::fs::write(&path, &text) {
                            tracing::warn!(error = %e, path = %path.display(), "elements artifact write failed");
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "ui elements build failed"),
            }
        }
        step_timings.capture_ms = capture_start.elapsed().as_millis() as u64;

        inject_hot_context(state_db, &run_id, &mut observation);

        let resolve_start = std::time::Instant::now();
        let action = engine
            .next_action(&opts.task, &observation, &history)
            .await
            .with_context(|| format!("engine failed at step {index}"))?;
        step_timings.resolve_ms = resolve_start.elapsed().as_millis() as u64;

        let mut record = StepRecord::new(index, action.clone());
        eprintln!(
            "[{index:02}] {} {}",
            action.risk().as_str(),
            describe(&action)
        );
        if let Some(sup) = &sup {
            sup.update(index as usize, opts.max_steps as usize, &describe(&action));
        }

        match action {
            Action::Done { summary } => {
                record.note = Some(format!("completed: {summary}"));
                write_record(&mut log_file, &record)?;
                persist_step_to_db(
                    state_db,
                    &run_id,
                    &record,
                    "completed",
                    shot_path_str.clone(),
                    Some(&step_timings),
                );
                outcome = Outcome::Completed(summary);
                break;
            }
            Action::Fail { reason } => {
                record.note = Some(format!("failed: {reason}"));
                write_record(&mut log_file, &record)?;
                persist_step_to_db(
                    state_db,
                    &run_id,
                    &record,
                    "failed",
                    shot_path_str.clone(),
                    Some(&step_timings),
                );
                outcome = Outcome::Failed(reason);
                break;
            }
            Action::CallUser { reason, prompt } => {
                let pause_note = format!("paused_human ({reason}): {prompt}");
                record.note = Some(pause_note.clone());
                write_record(&mut log_file, &record)?;
                persist_step_to_db(
                    state_db,
                    &run_id,
                    &record,
                    "paused_human",
                    shot_path_str.clone(),
                    Some(&step_timings),
                );
                let _ = std::fs::write(
                    run_dir.join("pause.json"),
                    serde_json::to_vec_pretty(&serde_json::json!({
                        "run_id": run_id,
                        "reason": reason,
                        "prompt": prompt,
                        "paused_at": chrono::Utc::now().to_rfc3339(),
                    }))?,
                );
                if let Some(db) = state_db {
                    let _ = db.pause_run(&run_id, &pause_note);
                }
                human_pauses += 1;
                outcome = Outcome::PausedForHuman { reason, prompt };
                break;
            }
            Action::Wait { ms } => {
                step_timings.settle_ms = ms;
                write_record(&mut log_file, &record)?;
                persist_step_to_db(
                    state_db,
                    &run_id,
                    &record,
                    "wait",
                    shot_path_str.clone(),
                    Some(&step_timings),
                );
                tokio::time::sleep(Duration::from_millis(ms)).await;
                continue;
            }
            Action::Screenshot => {
                write_record(&mut log_file, &record)?;
                persist_step_to_db(
                    state_db,
                    &run_id,
                    &record,
                    "screenshot",
                    shot_path_str.clone(),
                    Some(&step_timings),
                );
                continue;
            }
            Action::Zoom {
                x,
                y,
                width,
                height,
            } => {
                let scale = frame.as_ref().map(|f| f.scale).unwrap_or(1.0);
                match cua_io::capture_primary().and_then(|cap| {
                    cua_io::crop_region_jpeg(&cap.image, x, y, width, height, scale, 88)
                }) {
                    Ok((bytes, cw, ch)) => {
                        let zoom_path = run_dir.join(format!("step-{index:02}-zoom.jpg"));
                        let _ = std::fs::write(&zoom_path, &bytes);
                        pending_zoom_obs =
                            Some(cua_core::Observation::new(bytes, "image/jpeg", cw, ch));
                        record.note = Some(format!(
                            "zoomed region ({x},{y},{width}x{height}) at full resolution ({cw}x{ch}px)"
                        ));
                        engine.on_action_result(&record).await;
                    }
                    Err(e) => {
                        record.note = Some(format!("zoom failed: {e}"));
                        engine.on_action_result(&record).await;
                    }
                }
                write_record(&mut log_file, &record)?;
                persist_step_to_db(
                    state_db,
                    &run_id,
                    &record,
                    "zoom",
                    shot_path_str.clone(),
                    Some(&step_timings),
                );
                continue;
            }
            _ => {}
        }

        if opts.dry_run {
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                "dry_run",
                shot_path_str.clone(),
                Some(&step_timings),
            );
            outcome = Outcome::DryRun(describe(&action));
            break;
        }

        if !confirm_with_prefixes(
            &action,
            opts.yes,
            opts.allow_high,
            &opts.allow_prefixes,
            opts.approver.as_ref(),
        )
        .await?
        {
            blocked_actions += 1;
            record.note = Some("skipped: user declined".into());
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                "declined",
                shot_path_str.clone(),
                Some(&step_timings),
            );
            outcome = Outcome::Failed("action declined by user".into());
            break;
        }

        if let Action::RunCommand { command, shell, .. } = &action {
            let inject_start = std::time::Instant::now();
            match cua_io::run_command(command, *shell).await {
                Ok(out) => record.note = Some(out.to_note()),
                Err(e) => record.note = Some(format!("error: {e}")),
            }
            step_timings.inject_ms = inject_start.elapsed().as_millis() as u64;
            record.input_scale = frame.as_ref().map(|f| f.input_scale);
            let verdict = if record
                .note
                .as_deref()
                .is_some_and(|n| n.starts_with("error:"))
            {
                "error"
            } else {
                "executed"
            };
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                verdict,
                shot_path_str.clone(),
                Some(&step_timings),
            );
            engine.on_action_result(&record).await;
            history.push(record);
            continue;
        }

        if matches!(
            &action,
            Action::InvokeElement { .. } | Action::SetElementValue { .. }
        ) {
            let inject_start = std::time::Instant::now();
            match execute_semantic_action(&action).await {
                Ok(note) => record.note = Some(note),
                Err(e) => record.note = Some(format!("error: {e}")),
            }
            step_timings.inject_ms = inject_start.elapsed().as_millis() as u64;
            record.input_scale = frame.as_ref().map(|f| f.input_scale);
            let verdict = if record
                .note
                .as_deref()
                .is_some_and(|n| n.starts_with("error:"))
            {
                "error"
            } else {
                "executed"
            };
            write_record(&mut log_file, &record)?;
            persist_step_to_db(
                state_db,
                &run_id,
                &record,
                verdict,
                shot_path_str.clone(),
                Some(&step_timings),
            );
            engine.on_action_result(&record).await;
            history.push(record);
            continue;
        }

        // Reuse the pre-step observation hash so we don't pay for an extra capture
        // before the action, and reuse the post-action capture as step `index + 1`.
        let before_hash = if vision_engine {
            step_before_hash
        } else {
            None
        };

        // While the injected action executes, the control bar (if visible)
        // turns click-through so a click aimed under it lands on the real
        // target; the bar becomes interactive again right after.
        if let Some(sup) = &sup {
            sup.set_action_executing(true);
        }
        let inject_start = std::time::Instant::now();
        let result = tokio::task::spawn_blocking({
            let action = action.clone();
            let scale = frame.as_ref().map(|f| f.input_scale).unwrap_or(1.0);
            move || cua_io::apply(&action, scale)
        })
        .await
        .context("input task panicked")?;
        step_timings.inject_ms = inject_start.elapsed().as_millis() as u64;
        if let Some(sup) = &sup {
            sup.set_action_executing(false);
        }

        record.input_scale = frame.as_ref().map(|f| f.input_scale);
        match &result {
            Ok(()) => record.note = Some("executed".into()),
            Err(e) => record.note = Some(format!("error: {e}")),
        }

        let settle_start = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(opts.settle_ms)).await;
        step_timings.settle_ms = settle_start.elapsed().as_millis() as u64;

        let mut step_verdict = match &result {
            Ok(()) => "unverifiable",
            Err(_) => "error",
        };
        if let (Ok(()), Some(before)) = (&result, before_hash) {
            let verify_start = std::time::Instant::now();
            if let Ok((after_frame, after)) = cua_io::observe_with_hash(opts.max_edge, 80, false) {
                if after == before {
                    record.note = Some(
                        "executed, but the screen did not change; try a different approach".into(),
                    );
                    step_verdict = "unchanged";
                } else {
                    step_verdict = "changed";
                }
                cached_next_frame = Some((after_frame, after));
            }
            step_timings.verify_ms = verify_start.elapsed().as_millis() as u64;
        }

        write_record(&mut log_file, &record)?;
        persist_step_to_db(
            state_db,
            &run_id,
            &record,
            step_verdict,
            shot_path_str,
            Some(&step_timings),
        );
        engine.on_action_result(&record).await;
        history.push(record);
    }

    let ended_at = chrono::Utc::now().to_rfc3339();
    let total_tokens = engine.token_usage();
    let ledger = cua_core::RuntimeLedger {
        started_at: started_at.clone(),
        ended_at: ended_at.clone(),
        duration_ms: task_start.elapsed().as_millis() as u64,
        token_usage: total_tokens.unwrap_or_default(),
        blocked_actions,
        human_pauses,
        healed_elements: 0,
    };
    if let Some(db) = state_db {
        match &outcome {
            Outcome::PausedForHuman { reason, prompt } => {
                let pause_note = format!("paused_human ({reason}): {prompt}");
                if let Err(e) = db.pause_run(&run_id, &pause_note) {
                    warn!(error = %e, "failed to persist pause status to state db");
                }
            }
            _ => {
                let (status, verdict, summary) = match &outcome {
                    Outcome::Completed(s) => ("completed", Some(s.as_str()), s.clone()),
                    Outcome::Failed(s) => ("failed", Some(s.as_str()), s.clone()),
                    Outcome::StepLimit => ("step_limit", None, "step limit reached".to_string()),
                    Outcome::DryRun(s) => ("dry_run", Some(s.as_str()), s.clone()),
                    Outcome::PausedForHuman { .. } => unreachable!(),
                };
                if let Err(e) = db.finish_run(
                    &run_id,
                    status,
                    verdict,
                    Some(&summary),
                    history.len() as i64,
                    &ended_at,
                ) {
                    warn!(error = %e, "failed to persist run finish to state db");
                }
            }
        }
        if let Some(usage) = total_tokens {
            if let Err(e) = db.set_run_token_usage(&run_id, usage.total_tokens as i64) {
                warn!(error = %e, "failed to persist token usage to state db");
            }
        }
    }

    let report = RunReport {
        outcome,
        run_dir: run_dir.clone(),
        steps: history.len(),
        ledger,
    };
    std::fs::write(
        run_dir.join("outcome.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "task": opts.task,
            "outcome": report.summary(),
            "steps": report.steps,
            "token_usage": total_tokens,
            "ledger": report.ledger,
        }))?,
    )?;
    // Task over: the supervision bar (if any) stays up in standby — it is not
    // bound to this task — unless ✕ was pressed, in which case it hides while
    // the process winds down.
    if let Some(sup) = &sup {
        sup.end_task(&report.summary());
    }
    eprintln!("\n{}", report.summary());
    eprintln!("artifacts: {}", run_dir.display());
    Ok(report)
}

fn resolve_provider(requested: ProviderArg) -> Result<ProviderArg> {
    if requested != ProviderArg::Auto {
        return Ok(requested);
    }
    if std::env::var("ANTHROPIC_API_KEY").is_ok() {
        return Ok(ProviderArg::Anthropic);
    }
    if std::env::var("OPENAI_API_KEY").is_ok() || std::env::var("OPENROUTER_API_KEY").is_ok() {
        return Ok(ProviderArg::Openai);
    }
    if std::env::var("GEMINI_API_KEY").is_ok() || std::env::var("GOOGLE_API_KEY").is_ok() {
        return Ok(ProviderArg::Gemini);
    }
    bail!(
        "no model credentials: set ANTHROPIC_API_KEY, OPENAI_API_KEY, OPENROUTER_API_KEY, or GEMINI_API_KEY"
    )
}

fn build_engine(
    kind: EngineKind,
    provider: ProviderArg,
    model: Option<String>,
) -> Result<Box<dyn Engine>> {
    if kind == EngineKind::Code {
        let config = OpenAiConfig::from_env()?.with_model(model);
        eprintln!("provider: llm-code model={}", config.model);
        return Ok(Box::new(CodeEngine::new(config)));
    }

    match provider {
        ProviderArg::Anthropic => {
            let mut config = AnthropicConfig::from_env()?;
            if let Some(m) = model {
                config.model = m;
            }
            eprintln!("provider: anthropic model={}", config.model);
            Ok(Box::new(VisionEngine::new(config)))
        }
        ProviderArg::Gemini => {
            let config = GeminiConfig::from_env()?.with_model(model);
            eprintln!("provider: gemini-computer-use model={}", config.model);
            Ok(Box::new(GeminiVisionEngine::new(config)))
        }
        ProviderArg::Openai | ProviderArg::Auto => {
            let config = OpenAiConfig::from_env()?.with_model(model);
            eprintln!("provider: openai-compatible model={}", config.model);
            Ok(Box::new(OpenAiVisionEngine::new(config)))
        }
    }
}

fn write_record(file: &mut std::fs::File, record: &StepRecord) -> Result<()> {
    let line = serde_json::to_string(record)?;
    writeln!(file, "{line}")?;
    file.flush()?;
    Ok(())
}

fn persist_step_to_db(
    db: Option<&StateDb>,
    run_id: &str,
    record: &StepRecord,
    verdict: &str,
    screenshot_path: Option<String>,
    timings: Option<&state::StepTimings>,
) {
    let Some(db) = db else { return };
    let row =
        state::step_row_from_record_with_timings(run_id, record, verdict, screenshot_path, timings);
    if let Err(e) = db.upsert_step(&row) {
        warn!(error = %e, run_id = run_id, step = record.index, "failed to persist step to state db");
    }
}

pub fn describe(action: &Action) -> String {
    match action {
        Action::Screenshot => "screenshot".into(),
        Action::Zoom {
            x,
            y,
            width,
            height,
        } => format!("zoom ({x},{y},{width}x{height})"),
        Action::Click { at, button, double } => format!(
            "{}{}click at ({}, {})",
            if *double { "double " } else { "" },
            button_name(*button),
            at.x,
            at.y
        ),
        Action::Move { to } => format!("move to ({}, {})", to.x, to.y),
        Action::Drag { from, to } => {
            format!("drag ({}, {}) -> ({}, {})", from.x, from.y, to.x, to.y)
        }
        Action::Type { text, .. } => {
            let preview: String = text.chars().take(60).collect();
            format!("type {preview:?}")
        }
        Action::Key { combo } => format!("key {combo}"),
        Action::Scroll { at, dx, dy } => {
            format!("scroll ({dx}, {dy}) at ({}, {})", at.x, at.y)
        }
        Action::Wait { ms } => format!("wait {ms}ms"),
        Action::RunCommand {
            command,
            shell,
            from_reasoning,
        } => {
            let preview: String = command.chars().take(120).collect();
            // Whoever reads the prompt has to be able to see that this line did not
            // come from what the model chose to say.
            let origin = if *from_reasoning {
                " (from reasoning)"
            } else {
                ""
            };
            format!("run [{shell:?}] {preview}{origin}")
        }
        Action::InvokeElement { window_id, index } => {
            format!("invoke_element win={window_id} elem={index}")
        }
        Action::SetElementValue {
            window_id,
            index,
            text,
        } => {
            let preview: String = text.chars().take(60).collect();
            format!("set_element_value win={window_id} elem={index} {preview:?}")
        }
        Action::Done { summary } => format!("done: {summary}"),
        Action::Fail { reason } => format!("fail: {reason}"),
        Action::CallUser { reason, prompt } => {
            let preview: String = prompt.chars().take(60).collect();
            format!("call_user ({reason}): {preview}")
        }
    }
}

/// Effective `(ui_tree, ui_elements)` flags: tasks routed to `EngineKind::Access`
/// automatically enable both accessibility tree and unified element registry.
pub fn effective_ui_flags(kind: EngineKind, ui_tree: bool, ui_elements: bool) -> (bool, bool) {
    let access_routed = kind == EngineKind::Access;
    (ui_tree || access_routed, ui_elements || access_routed)
}

fn inject_hot_context(db: Option<&StateDb>, run_id: &str, observation: &mut cua_core::Observation) {
    let Some(db) = db else { return };
    let Ok(recent) = db.recent_step_summaries(run_id, 6) else {
        return;
    };
    let summary = state::hot_context_summary(&recent);
    if summary.is_empty() {
        return;
    }
    let existing = observation.ui_tree.take().unwrap_or_default();
    observation.ui_tree = Some(if existing.is_empty() {
        summary
    } else {
        format!("{existing}\n\n{summary}")
    });
}

fn resolve_window_element(window_id: u32, index: usize) -> Result<cua_engine_access::UiNode> {
    let windows = cua_io::list_windows(None, false).unwrap_or_default();
    let (app, title, pid) = windows
        .iter()
        .find(|w| w.id == window_id)
        .map(|w| (w.app.clone(), w.title.clone(), w.pid))
        .unwrap_or_default();
    cua_core::security::HostGuard::verify_target(pid, &app, &title)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let snap = cua_engine_access::snapshot_window(window_id, &app, &title, pid, 600, 12)?;
    snap.nodes
        .iter()
        .find(|n| n.index == index)
        .or_else(|| snap.nodes.get(index))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no element at index {index} in window {window_id}"))
}

fn fallback_click_element(window_id: u32, node: &cua_engine_access::UiNode) -> Result<(i32, i32)> {
    let _ = cua_engine_access::focus_window(window_id);
    let cx = node.rect.0 + node.rect.2 / 2;
    let cy = node.rect.1 + node.rect.3 / 2;
    cua_io::apply(
        &Action::Click {
            at: cua_core::Point::new(cx, cy),
            button: Default::default(),
            double: false,
        },
        1.0,
    )?;
    Ok((cx, cy))
}

/// Execute a semantic `Action::InvokeElement` or `Action::SetElementValue` via `cua-engine-access`,
/// falling back gracefully to focus + coordinate input if the control lacks semantic patterns.
pub async fn execute_semantic_action(action: &Action) -> Result<String> {
    let action = action.clone();
    tokio::task::spawn_blocking(move || match action {
        Action::InvokeElement { window_id, index } => {
            let node = resolve_window_element(window_id, index)?;
            if let Ok(outcome) =
                cua_engine_access::secondary_action(window_id, &node.signature, "invoke")
            {
                return Ok(format!(
                    "invoked {} {:?} state={:?}",
                    outcome.element.control_type, outcome.element.name, outcome.state
                ));
            }
            let (cx, cy) = fallback_click_element(window_id, &node)?;
            Ok(format!(
                "clicked semantic fallback ({cx},{cy}) for elem {index}"
            ))
        }
        Action::SetElementValue {
            window_id,
            index,
            text,
        } => {
            let node = resolve_window_element(window_id, index)?;
            let target = cua_engine_access::target::Target {
                name: if !node.automation_id.is_empty() {
                    format!("id:{}", node.automation_id)
                } else {
                    node.name.clone()
                },
                role: Some(node.control_type.clone()),
                nth: None,
                container: None,
            };
            if let Ok(Some(report)) = cua_engine_access::set_value_target_in_window(
                Some(window_id),
                &target,
                &text,
                600,
                12,
            ) {
                return Ok(format!(
                    "set_element_value effect={}",
                    report.effect.as_str()
                ));
            }
            let (cx, cy) = fallback_click_element(window_id, &node)?;
            cua_io::apply(
                &Action::Type {
                    text,
                    interval_ms: 8,
                },
                1.0,
            )?;
            Ok(format!(
                "typed semantic fallback ({cx},{cy}) for elem {index}"
            ))
        }
        other => anyhow::bail!("not a semantic action: {other:?}"),
    })
    .await
    .context("semantic action task panicked")?
}

fn button_name(b: cua_core::MouseButton) -> &'static str {
    match b {
        cua_core::MouseButton::Left => "left ",
        cua_core::MouseButton::Right => "right ",
        cua_core::MouseButton::Middle => "middle ",
    }
}

/// Confidence floor applied to OCR lines before the registry merge (the B3
/// fix for SOC's "ignore the score" defect). Windows Media.Ocr reports 1.0
/// (no score in the API); the floor therefore bites on tesseract.
const OCR_CONFIDENCE_FLOOR: f32 = 0.5;

/// Builds the unified element registry text for one observation, **per
/// window**: each visible window gets its own `snapshot_window` + its own
/// `observe_group(window_id)` call — the exact engine and scope key
/// `window_state` uses, so a control's number here IS its element_index —
/// merged with the OCR lines that fall inside that window's rectangle
/// (batch B4), rendered without coordinates, and segmented with a
/// `# window` header like the tree text. Cross-window id collisions are
/// structurally impossible: every window merges into its own table.
///
/// OCR boxes with no containing window are dropped (they have no
/// addressable home); the count is logged once at debug.
/// Normalize a physical screen pixel rectangle `(x, y, w, h)` into `[0, 1]`
/// coordinates using the physical screen dimensions (NOT the downscaled model
/// image dimensions).
fn normalize_physical_rect(
    rect: (i32, i32, i32, i32),
    physical_screen: (u32, u32),
) -> Option<cua_engine_perception::Bbox> {
    let (x, y, w, h) = rect;
    let (sw, sh) = (physical_screen.0 as f32, physical_screen.1 as f32);
    if sw <= 0.0 || sh <= 0.0 || w <= 0 || h <= 0 {
        return None;
    }
    cua_engine_perception::Bbox::new(
        (x as f32 / sw).clamp(0.0, 1.0),
        (y as f32 / sh).clamp(0.0, 1.0),
        ((x + w) as f32 / sw).clamp(0.0, 1.0),
        ((y + h) as f32 / sh).clamp(0.0, 1.0),
    )
    .ok()
}

fn build_elements_text(
    observation: &cua_core::Observation,
    physical_size: Option<(u32, u32)>,
) -> anyhow::Result<String> {
    use cua_engine_perception::ocr::{make_backend, prepare_ocr_boxes, OcrBackendKind};
    use cua_engine_perception::registry::{merge_access_and_ocr, AccessElement};

    let (screen_w, screen_h) = physical_size.unwrap_or((observation.width, observation.height));
    let windows = cua_io::list_windows(None, false).unwrap_or_default();

    let mut ocr_boxes: Vec<cua_engine_perception::merge::OcrBox> = Vec::new();
    if !observation.image.is_empty() {
        let frame = image::load_from_memory(&observation.image)
            .map_err(|e| anyhow::anyhow!("decode observation image: {e}"))?
            .to_rgb8();
        if let Some(backend) = make_backend(OcrBackendKind::from_env())? {
            let lines = backend.detect(&frame)?;
            ocr_boxes = prepare_ocr_boxes(lines, OCR_CONFIDENCE_FLOOR);
        }
    }
    // Window rectangles in normalized screen space, for OCR attribution.
    let window_rect = |w: &cua_io::WindowInfo| -> Option<(f32, f32, f32, f32)> {
        let b = normalize_physical_rect(
            (w.x, w.y, w.width as i32, w.height as i32),
            (screen_w, screen_h),
        )?;
        Some((b.x1, b.y1, b.x2, b.y2))
    };

    let mut segments: Vec<String> = Vec::new();
    let homeless = ocr_boxes
        .iter()
        .filter(|o| {
            let cx = (o.bbox.x1 + o.bbox.x2) / 2.0;
            let cy = (o.bbox.y1 + o.bbox.y2) / 2.0;
            !windows.iter().any(|w| {
                window_rect(w)
                    .map(|(x1, y1, x2, y2)| cx >= x1 && cx <= x2 && cy >= y1 && cy <= y2)
                    .unwrap_or(false)
            })
        })
        .count();
    for w in &windows {
        let (wx1, wy1, wx2, wy2) = match window_rect(w) {
            Some(r) => r,
            None => continue,
        };
        let w_ocr: Vec<cua_engine_perception::merge::OcrBox> = ocr_boxes
            .iter()
            .filter(|o| {
                let cx = (o.bbox.x1 + o.bbox.x2) / 2.0;
                let cy = (o.bbox.y1 + o.bbox.y2) / 2.0;
                cx >= wx1 && cx <= wx2 && cy >= wy1 && cy <= wy2
            })
            .cloned()
            .collect();

        // Same engine, same scope key as window_state: observe_group keys by
        // `window_id|signature` inside scope `window_id`, so a control seen
        // here and by window_state gets the SAME element_index.
        let mut snap =
            match cua_engine_access::snapshot_window(w.id, &w.app, &w.title, w.pid, 60, 1) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(window = w.id, error = %e, "per-window snapshot failed");
                    continue;
                }
            };
        let _view = crate::elements::observe_group(
            w.id,
            vec![crate::elements::TreePart {
                window_id: w.id,
                title: w.title.clone(),
                related: false,
                snapshot: &mut snap,
            }],
            false,
        );
        let access: Vec<AccessElement> = snap
            .nodes
            .iter()
            .filter_map(|n| {
                // UIA/AT-SPI bounding rectangles are SCREEN physical pixels
                // (CurrentBoundingRectangle) — normalize directly against the
                // physical screen dimensions, not the downscaled model frame.
                let bbox = normalize_physical_rect(n.rect, (screen_w, screen_h))?;
                Some(AccessElement {
                    bbox,
                    role: n.control_type.clone(),
                    name: (!n.name.is_empty()).then(|| n.name.clone()),
                    interactive: is_interactive_role(&n.control_type),
                    address: Some(n.index as u32),
                })
            })
            .collect();

        let table = merge_access_and_ocr(&access, &w_ocr)?;
        let text = table.to_model_text();
        if text.is_empty() {
            continue;
        }
        segments.push(format!("# window {} \"{}\"\n{text}", w.id, w.title));
    }
    if homeless > 0 {
        tracing::debug!(
            dropped = homeless,
            "OCR boxes with no containing window dropped"
        );
    }
    Ok(segments.join("\n"))
}

/// Roles treated as actionable when mapping the tree to access elements.
fn is_interactive_role(control_type: &str) -> bool {
    matches!(
        control_type,
        "Button"
            | "MenuItem"
            | "Edit"
            | "CheckBox"
            | "RadioButton"
            | "ComboBox"
            | "ListItem"
            | "TabItem"
            | "Hyperlink"
            | "TreeItem"
            | "SplitButton"
            | "ToggleButton"
            | "Spinner"
            | "Slider"
            | "List"
            | "Tab"
            | "Tree"
            | "Menu"
            | "MenuBar"
            | "ComboBoxItem"
    )
}

pub fn default_run_dir() -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    PathBuf::from(".runs").join(stamp.to_string())
}

/// Preserve explicit paths, but reserve a fresh default directory before opening
/// any logs. Its basename is also the SQLite run ID.
pub(crate) fn prepare_run_dir(
    requested: Option<&Path>,
    default: impl FnOnce() -> PathBuf,
) -> std::io::Result<PathBuf> {
    if let Some(dir) = requested {
        std::fs::create_dir_all(dir)?;
        return Ok(dir.to_owned());
    }

    let base = default();
    if let Some(parent) = base.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut dir = base.clone();
    let mut suffix = 0u64;
    loop {
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                suffix += 1;
                let mut candidate = base.clone().into_os_string();
                candidate.push(format!("-{suffix}"));
                dir = candidate.into();
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cua_core::ShellKind;

    #[test]
    fn same_second_runs_reserve_distinct_directories() {
        let root = std::env::temp_dir().join(format!(
            "cua-hub-run-dirs-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ));
        let base = root.join("20261201-120000");
        let reserve = || prepare_run_dir(None, || base.clone()).unwrap();
        assert_eq!(reserve(), base);
        let mut dirs = std::thread::scope(|scope| {
            let first = scope.spawn(reserve);
            [reserve(), first.join().unwrap()]
        });
        dirs.sort();
        assert_eq!(
            dirs,
            [
                root.join("20261201-120000-1"),
                root.join("20261201-120000-2")
            ]
        );
        assert!(dirs.iter().all(|dir| dir.is_dir()));
        assert_eq!(prepare_run_dir(Some(&base), default_run_dir).unwrap(), base);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn approver(answer: bool) -> Approver {
        std::sync::Arc::new(move |_risk, _description| {
            Box::pin(async move { answer })
                as std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
        })
    }

    fn command(text: &str) -> Action {
        Action::RunCommand {
            command: text.to_string(),
            shell: ShellKind::Auto,
            from_reasoning: false,
        }
    }

    #[tokio::test]
    async fn a_read_needs_no_decision() {
        assert!(confirm(&command("ls -la"), false, false, None)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn an_unlisted_command_asks_the_client_when_yes_is_off() {
        assert!(
            confirm(&command("cargo build"), false, false, Some(&approver(true)))
                .await
                .unwrap()
        );
        let declined = confirm(
            &command("cargo build"),
            false,
            false,
            Some(&approver(false)),
        )
        .await;
        assert!(
            declined.is_err(),
            "a declined confirmation must stop the action"
        );
    }

    #[tokio::test]
    async fn yes_does_not_buy_a_destructive_command() {
        // The bypass chain was: an unrecognised teardown classified as Medium, and
        // `yes` waved every Medium through. The classifier now calls it High, and
        // High is never satisfied by `yes` alone.
        let outcome = confirm(&command("rm -rf /tmp/build"), true, false, None).await;
        let message = outcome.unwrap_err().to_string();
        assert!(
            message.contains("allow-high") || message.contains("allow_high"),
            "the error has to name the switch that would actually allow it: {message}"
        );
    }

    #[tokio::test]
    async fn a_destructive_command_needs_an_explicit_decision() {
        assert!(confirm(
            &command("rm -rf /tmp/build"),
            false,
            false,
            Some(&approver(true))
        )
        .await
        .unwrap());
        assert!(confirm(&command("rm -rf /tmp/build"), false, true, None)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn no_channel_means_no_run() {
        // `cargo test` stdin is not a terminal, which is the headless MCP case:
        // silence is not consent, and there is nothing to ask.
        assert!(confirm(&command("cargo build"), false, false, None)
            .await
            .is_err());
    }
}

#[cfg(test)]
mod elements_tests {
    use super::*;

    #[test]
    fn interactive_roles_cover_actionable_controls_only() {
        for role in ["Button", "Edit", "MenuItem", "CheckBox", "Hyperlink"] {
            assert!(is_interactive_role(role), "{role} should be interactive");
        }
        for role in ["Text", "Image", "Pane", "Window", "Document", ""] {
            assert!(
                !is_interactive_role(role),
                "{role} should not be interactive"
            );
        }
    }

    /// Real-machine evidence (Windows session): the registry text builds from
    /// a live snapshot + OCR with no model involved. Ignored by default — run
    /// explicitly: `cargo test -p cua-cli -- --ignored elements_registry_smoke`
    #[test]
    #[ignore = "real-machine: needs a desktop session with OCR language packs"]
    fn elements_registry_smoke() {
        let obs = cua_core::Observation {
            image: std::fs::read("registry-smoke-frame.png").unwrap_or_default(),
            media_type: "image/png".into(),
            width: 0,
            height: 0,
            cursor: None,
            ui_tree: None,
            ui_elements: None,
        };
        // No frame file handy: width/height zero would skip normalization —
        // capture one live instead through the io crate's primary capture.
        let _ = obs;
        let mut obs = cua_core::Observation::empty();
        let captured = cua_io::capture::capture_primary().expect("primary capture");
        obs.image = {
            use image::ImageEncoder;
            let rgb = image::DynamicImage::ImageRgba8(captured.image).to_rgb8();
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .expect("encode");
            png
        };
        obs.width = captured.width;
        obs.height = captured.height;
        let text = build_elements_text(&obs, Some((captured.width, captured.height)))
            .expect("registry build");
        println!("--- element registry ({} chars) ---", text.len());
        println!("{text}");
        assert!(
            !text.is_empty(),
            "a real desktop yields a non-empty registry"
        );
        assert!(
            !text.contains("bbox"),
            "no coordinates leak into the text form"
        );
        // Unification shape: per-window segments, and the ids inside a
        // segment are that window's element_index from the shared registry.
        assert!(
            text.contains("# window"),
            "per-window segments expected: {text}"
        );
        assert!(
            !text.contains("[0]"),
            "unaddressed elements must render unnumbered: {text}"
        );
    }

    #[test]
    fn normalize_physical_rect_scales_against_physical_not_model_dims() {
        // On a 1920x1080 screen downscaled to 1568x882 for the model, a button
        // at physical x=1600..1800 must map to ~0.833..0.9375, not clamp to 1.0.
        let bbox = normalize_physical_rect((1600, 540, 200, 54), (1920, 1080))
            .expect("valid normalized bbox");
        assert!((bbox.x1 - (1600.0 / 1920.0)).abs() < 1e-5);
        assert!((bbox.x2 - (1800.0 / 1920.0)).abs() < 1e-5);
        assert!((bbox.y1 - 0.5).abs() < 1e-5);
        assert!(bbox.x2 < 0.95);
    }

    #[test]
    fn access_engine_auto_enables_ui_tree_and_elements() {
        assert_eq!(
            effective_ui_flags(EngineKind::Access, false, false),
            (true, true)
        );
        assert_eq!(
            effective_ui_flags(EngineKind::Vision, false, false),
            (false, false)
        );
        assert_eq!(
            effective_ui_flags(EngineKind::Vision, false, true),
            (false, true)
        );
    }

    struct PrefsPathGuard(Option<std::ffi::OsString>);

    impl PrefsPathGuard {
        fn set_to(path: &std::path::Path) -> Self {
            let prev = std::env::var_os("CUA_HUB_PREFS_PATH");
            std::env::set_var("CUA_HUB_PREFS_PATH", path);
            Self(prev)
        }
    }

    impl Drop for PrefsPathGuard {
        fn drop(&mut self) {
            cua_io::supervise::global_state().reset_running();
            match &self.0 {
                Some(v) => std::env::set_var("CUA_HUB_PREFS_PATH", v),
                None => std::env::remove_var("CUA_HUB_PREFS_PATH"),
            }
        }
    }

    #[tokio::test]
    async fn instant_macro_executes_without_llm_and_persists_step_timings() {
        // Serialize with control/pointer state tests and point CUA_HUB_PREFS_PATH
        // at an isolated prefs file so parallel release/pause operations cannot
        // flip check_agent_control() mid-test.
        let _global_guard = crate::mcp::chain::TEST_GLOBAL_LOCK.lock().await;
        let tmp =
            std::env::temp_dir().join(format!("cua-hub-instant-macro-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let _prefs_guard = PrefsPathGuard::set_to(&tmp.join("control_prefs.json"));
        cua_io::control::update_prefs(
            |p| {
                p.manual_hold = false;
                p.control_paused = false;
                p.control_stopped = false;
            },
            true,
        );
        let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Agent);
        let db = StateDb::open(&tmp.join("state.db")).expect("temp state db");

        let instant =
            cua_router::try_instant_macro("向下滚动").expect("scroll_down macro should match");
        let opts = RunOptions {
            task: "向下滚动".to_string(),
            yes: true,
            run_dir: Some(tmp.clone()),
            supervise: false,
            ..Default::default()
        };

        let mut executed: Vec<Action> = Vec::new();
        let report = run_instant_macro_with(&opts, instant, 3, Some(&db), |a| {
            executed.push(a.clone());
            Ok(())
        })
        .await
        .expect("instant macro should succeed");

        assert!(report.is_success(), "report: {:?}", report.outcome);
        assert_eq!(report.steps, 1);
        assert_eq!(executed.len(), 1);
        assert_eq!(report.ledger.token_usage.total_tokens, 0);

        let run_id = tmp.file_name().unwrap().to_str().unwrap();
        let rows = db.list_steps(run_id).expect("read steps");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].verdict, "executed");
        let timings_str = rows[0]
            .timings_json
            .as_deref()
            .expect("timings_json must be persisted");
        let timings: state::StepTimings =
            serde_json::from_str(timings_str).expect("valid StepTimings JSON");
        assert_eq!(timings.resolve_ms, 3);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn instant_macro_enforces_policy_confirm_gate() {
        let tmp =
            std::env::temp_dir().join(format!("cua-hub-instant-macro-deny-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let db = StateDb::open(&tmp.join("state.db")).expect("temp state db");

        // Medium-risk action with yes=false and no approver must be refused by policy::confirm.
        let instant = cua_router::InstantMacro {
            name: "test_medium",
            actions: vec![Action::RunCommand {
                command: "touch /tmp/cua-policy-test".to_string(),
                shell: cua_core::ShellKind::Auto,
                from_reasoning: false,
            }],
        };
        let opts = RunOptions {
            task: "test_medium".to_string(),
            yes: false,
            allow_high: false,
            approver: None,
            run_dir: Some(tmp.clone()),
            supervise: false,
            ..Default::default()
        };

        let mut called = false;
        let report = run_instant_macro_with(&opts, instant, 1, Some(&db), |_| {
            called = true;
            Ok(())
        })
        .await
        .expect("run_instant_macro_with returns failed report on policy decline");

        assert!(!called, "executor must not run when policy declines");
        assert!(!report.is_success());
        assert_eq!(report.ledger.blocked_actions, 1);

        let run_id = tmp.file_name().unwrap().to_str().unwrap();
        let rows = db.list_steps(run_id).expect("read steps");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].verdict, "declined");
        assert!(rows[0].timings_json.is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn orchestrator_instant_macro_dry_run_skips_llm_without_api_key() {
        let tmp =
            std::env::temp_dir().join(format!("cua-hub-orch-instant-macro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let report = crate::orchestrator::run(crate::orchestrator::OrchestrateOptions {
            task: "scroll down".to_string(),
            dry_run: true,
            run_dir: Some(tmp.clone()),
            ..Default::default()
        })
        .await
        .expect("orchestrator instant macro dry_run should succeed without LLM keys");

        assert!(report.success);
        assert!(report.dry_run);
        assert_eq!(report.plan.len(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn prefix_preapproval_blocks_reasoning_recovered_commands() {
        let prefixes = cua_core::policy::parse_allow_prefixes("cargo build");
        let stated = Action::RunCommand {
            command: "cargo build --release".to_string(),
            shell: cua_core::ShellKind::Auto,
            from_reasoning: false,
        };
        assert!(
            confirm_with_prefixes(&stated, false, false, &prefixes, None)
                .await
                .is_ok()
        );
        let inferred = Action::RunCommand {
            command: "cargo build --release".to_string(),
            shell: cua_core::ShellKind::Auto,
            from_reasoning: true,
        };
        assert!(
            confirm_with_prefixes(&inferred, false, false, &prefixes, None)
                .await
                .is_err()
        );
    }
}
