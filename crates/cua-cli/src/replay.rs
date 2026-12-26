//! Run history and deterministic replay of a recorded `steps.jsonl`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use cua_core::{Action, StepRecord};
use serde::Serialize;

use crate::runner;

#[derive(Debug, Clone, Serialize)]
pub struct RunSummary {
    pub dir: PathBuf,
    pub task: String,
    pub outcome: String,
    pub steps: u64,
    pub modified: String,
}

/// List recent runs, preferring SQLite state when available and falling back
/// to filesystem scanning under `root` (usually `.runs`).
pub fn list_runs(root: &Path, limit: usize) -> Result<Vec<RunSummary>> {
    // Opportunistically migrate legacy run dirs into SQLite so future queries
    // are served from the DB. Best-effort: ignore migration errors.
    if let Some(db) = cua_core::state::global_db() {
        let _ = cua_core::state::migrate_legacy_runs_root(db, root);
        if let Ok(rows) = db.list_runs(limit) {
            let out = rows
                .into_iter()
                .map(|r| {
                    let modified = r
                        .ended_at
                        .clone()
                        .or_else(|| Some(r.started_at.clone()))
                        .unwrap_or_default();
                    let outcome = r
                        .summary
                        .clone()
                        .or_else(|| r.final_verdict.clone())
                        .unwrap_or_else(|| r.status.clone());
                    RunSummary {
                        dir: root.join(&r.run_id),
                        task: r.goal,
                        outcome,
                        steps: r.step_count.max(0) as u64,
                        modified,
                    }
                })
                .collect::<Vec<_>>();
            if !out.is_empty() || !has_filesystem_runs(root) {
                return Ok(out);
            }
        }
    }

    list_runs_from_fs(root, limit)
}

fn has_filesystem_runs(root: &Path) -> bool {
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && (path.join("steps.jsonl").exists() || path.join("outcome.json").exists())
            {
                return true;
            }
        }
    }
    false
}

fn list_runs_from_fs(root: &Path, limit: usize) -> Result<Vec<RunSummary>> {
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let has_log = path.join("steps.jsonl").exists() || path.join("outcome.json").exists();
            if !has_log {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            dirs.push((modified, path));
        }
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.0));

    let mut out = Vec::new();
    for (modified, path) in dirs.into_iter().take(limit) {
        let meta = read_outcome(&path);
        out.push(RunSummary {
            dir: path,
            task: meta.0,
            outcome: meta.1,
            steps: meta.2,
            modified: chrono::DateTime::<chrono::Local>::from(modified)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
        });
    }
    Ok(out)
}

fn read_outcome(dir: &Path) -> (String, String, u64) {
    let value = std::fs::read_to_string(dir.join("outcome.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    match value {
        Some(v) => (
            v["task"].as_str().unwrap_or_default().to_string(),
            v["outcome"].as_str().unwrap_or_default().to_string(),
            v["steps"].as_u64().unwrap_or(0),
        ),
        None => (String::new(), "(no outcome.json)".into(), 0),
    }
}

#[derive(Clone)]
pub struct ReplayOptions {
    pub dir: PathBuf,
    pub dry_run: bool,
    pub yes: bool,
    pub allow_high: bool,
    /// Named command prefixes pre-approved without setting blunt `allow_high`.
    pub allow_prefixes: Vec<String>,
    pub max_steps: Option<u32>,
    /// High-risk approval hook (MCP elicitation); `None` keeps the CLI gate.
    pub approver: Option<runner::Approver>,
}

#[derive(Debug, Serialize)]
pub struct ReplayReport {
    pub dir: PathBuf,
    pub executed: usize,
    pub skipped: usize,
    pub dry_run: bool,
}

impl ReplayReport {
    pub fn summary(&self) -> String {
        format!(
            "{} replay: {} executed, {} skipped",
            if self.dry_run { "dry-run" } else { "done" },
            self.executed,
            self.skipped
        )
    }
}

pub async fn replay(opts: ReplayOptions) -> Result<ReplayReport> {
    let path = opts.dir.join("steps.jsonl");
    let file = std::fs::File::open(&path).with_context(|| format!("open {}", path.display()))?;
    let reader = std::io::BufReader::new(file);

    let mut records: Vec<StepRecord> = Vec::new();
    for (lineno, line) in std::io::BufRead::lines(reader).enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let record: StepRecord = serde_json::from_str(&line)
            .with_context(|| format!("parse {} line {}", path.display(), lineno + 1))?;
        records.push(record);
    }
    if records.is_empty() {
        anyhow::bail!("no steps recorded in {}", path.display());
    }

    let mut executed = 0usize;
    let mut skipped = 0usize;

    for record in &records {
        if let Some(max) = opts.max_steps {
            if record.index >= max {
                skipped += 1;
                continue;
            }
        }

        let action = &record.action;
        match action {
            Action::Done { .. }
            | Action::Fail { .. }
            | Action::CallUser { .. }
            | Action::Screenshot
            | Action::Zoom { .. } => {
                skipped += 1;
                continue;
            }
            Action::Wait { ms } => {
                eprintln!("[{:02}] wait {ms}ms", record.index);
                if !opts.dry_run {
                    tokio::time::sleep(Duration::from_millis(*ms)).await;
                }
                executed += 1;
                continue;
            }
            _ => {}
        }

        eprintln!(
            "[{:02}] {} {} (scale {})",
            record.index,
            action.risk().as_str(),
            runner::describe(action),
            record.input_scale.unwrap_or(1.0)
        );

        if opts.dry_run {
            executed += 1;
            continue;
        }

        if !runner::confirm_with_prefixes(
            action,
            opts.yes,
            opts.allow_high,
            &opts.allow_prefixes,
            opts.approver.as_ref(),
        )
        .await?
        {
            skipped += 1;
            continue;
        }

        if let Action::RunCommand { command, shell, .. } = action {
            let out = cua_io::run_command(command, *shell).await?;
            eprintln!("      -> {}", out.to_note().replace('\n', " | "));
            executed += 1;
            continue;
        }
        if matches!(
            action,
            Action::InvokeElement { .. } | Action::SetElementValue { .. }
        ) {
            let note = runner::execute_semantic_action(action).await?;
            eprintln!("      -> {note}");
            executed += 1;
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        }

        let action = action.clone();
        let scale = record.input_scale.unwrap_or(1.0);
        tokio::task::spawn_blocking(move || cua_io::apply(&action, scale))
            .await
            .context("input task panicked")??;
        executed += 1;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    Ok(ReplayReport {
        dir: opts.dir,
        executed,
        skipped,
        dry_run: opts.dry_run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_summary_from_outcome() {
        // Use a dedicated isolated parent directory and query the filesystem
        // listing directly so ambient run directories and the process-global
        // SQLite database cannot crowd out or shadow this fixture.
        let root = std::env::temp_dir().join(format!(
            "cua-replay-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let dir = root.join("run-demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("outcome.json"),
            r#"{"task":"demo","outcome":"completed: ok","steps":3}"#,
        )
        .unwrap();
        let runs = list_runs_from_fs(&root, 10).unwrap();
        assert!(runs.iter().any(|r| r.task == "demo" && r.steps == 3));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn report_summary_mentions_counts() {
        let r = ReplayReport {
            dir: PathBuf::from("x"),
            executed: 2,
            skipped: 1,
            dry_run: true,
        };
        assert!(r.summary().contains("2 executed"));
    }
}
