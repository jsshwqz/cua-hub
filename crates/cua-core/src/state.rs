//! Embedded SQLite state store for runs, steps, task KV, and element cache.
//!
//! Default path: `~/.cua-hub/state.db`, overridable via `CUA_HUB_DB_PATH`.
//! The database is bundled into the binary via `rusqlite`'s `bundled` feature.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Action, StepRecord};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS runs (
    run_id          TEXT PRIMARY KEY,
    goal            TEXT NOT NULL,
    status          TEXT NOT NULL,
    entry_point     TEXT NOT NULL DEFAULT '',
    engine          TEXT NOT NULL DEFAULT '',
    pause_reason    TEXT,
    token_usage     INTEGER NOT NULL DEFAULT 0,
    started_at      TEXT NOT NULL,
    ended_at        TEXT,
    final_verdict   TEXT,
    summary         TEXT,
    step_count      INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS run_steps (
    run_id              TEXT NOT NULL,
    step_idx            INTEGER NOT NULL,
    ts                  TEXT NOT NULL,
    action_type         TEXT NOT NULL,
    action_json         TEXT NOT NULL,
    target_desc         TEXT,
    verdict             TEXT NOT NULL DEFAULT 'unverifiable',
    change_summary      TEXT,
    error_code          TEXT,
    screenshot_path     TEXT,
    observation_digest  TEXT,
    timings_json        TEXT,
    PRIMARY KEY (run_id, step_idx)
);

CREATE TABLE IF NOT EXISTS task_kv (
    namespace   TEXT NOT NULL,
    key         TEXT NOT NULL,
    value_json  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (namespace, key)
);

CREATE TABLE IF NOT EXISTS element_cache (
    scope_key       TEXT NOT NULL,
    element_ref     TEXT NOT NULL,
    selector_hint   TEXT NOT NULL,
    last_seen_at    TEXT NOT NULL,
    hit_count       INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (scope_key, element_ref)
);

CREATE INDEX IF NOT EXISTS idx_runs_started_at ON runs(started_at DESC);
CREATE INDEX IF NOT EXISTS idx_run_steps_run_id ON run_steps(run_id, step_idx);
"#;

/// Resolve the default state database path (`data/state.db` relative to the
/// project working directory, or overridden by `CUA_HUB_DB_PATH`).
pub fn default_db_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CUA_HUB_DB_PATH") {
        let p = PathBuf::from(p);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    PathBuf::from("data").join("state.db")
}

/// Five-stage step latency telemetry in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTimings {
    pub resolve_ms: u64,
    pub capture_ms: u64,
    pub inject_ms: u64,
    pub settle_ms: u64,
    pub verify_ms: u64,
}

impl StepTimings {
    pub fn total_ms(&self) -> u64 {
        self.resolve_ms
            .saturating_add(self.capture_ms)
            .saturating_add(self.inject_ms)
            .saturating_add(self.settle_ms)
            .saturating_add(self.verify_ms)
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// A lightweight run summary matching the shape used by `list_runs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRow {
    pub run_id: String,
    pub goal: String,
    pub status: String,
    pub entry_point: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub pause_reason: Option<String>,
    #[serde(default)]
    pub token_usage: i64,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub final_verdict: Option<String>,
    pub summary: Option<String>,
    pub step_count: i64,
}

/// A single persisted step record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunStepRow {
    pub run_id: String,
    pub step_idx: i64,
    pub ts: String,
    pub action_type: String,
    pub action_json: String,
    pub target_desc: Option<String>,
    pub verdict: String,
    pub change_summary: Option<String>,
    pub error_code: Option<String>,
    pub screenshot_path: Option<String>,
    pub observation_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings_json: Option<String>,
}

/// Embedded state database. Wraps a rusqlite connection behind a mutex so it
/// can be shared across async tasks (rusqlite::Connection is not Sync).
pub struct StateDb {
    conn: Mutex<Connection>,
    path: PathBuf,
}

impl std::fmt::Debug for StateDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateDb").field("path", &self.path).finish()
    }
}

/// Global process-wide state DB handle, lazily opened on first use.
static GLOBAL_DB: OnceLock<Result<StateDb, String>> = OnceLock::new();

/// Open (or return) the process-global state DB at the default path.
/// Returns `None` if the DB cannot be opened; callers should degrade gracefully.
pub fn global_db() -> Option<&'static StateDb> {
    match GLOBAL_DB.get_or_init(|| {
        let path = default_db_path();
        StateDb::open(&path).map_err(|e| e.to_string())
    }) {
        Ok(db) => Some(db),
        Err(e) => {
            eprintln!("state db unavailable; continuing without SQLite: {e}");
            None
        }
    }
}

/// Open a state DB at an explicit path (useful for tests).
pub fn open_at(path: &Path) -> Result<StateDb, rusqlite::Error> {
    StateDb::open(path)
}

impl StateDb {
    /// Open or create the state database at `path`, applying schema migrations.
    pub fn open(path: &Path) -> Result<Self, rusqlite::Error> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        conn.execute_batch(SCHEMA_SQL)?;
        // Idempotent column migrations for pre-existing state.db files.
        for stmt in [
            "ALTER TABLE runs ADD COLUMN engine TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE runs ADD COLUMN pause_reason TEXT",
            "ALTER TABLE runs ADD COLUMN token_usage INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE run_steps ADD COLUMN timings_json TEXT",
        ] {
            let _ = conn.execute(stmt, []);
        }
        Ok(Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
    ) -> Result<T, rusqlite::Error> {
        let conn = self.conn.lock().expect("state db lock poisoned");
        f(&conn)
    }

    /// Insert or replace a run row.
    pub fn upsert_run(&self, run: &RunRow) -> Result<(), rusqlite::Error> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO runs (run_id, goal, status, entry_point, engine, pause_reason, token_usage, started_at, ended_at, final_verdict, summary, step_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(run_id) DO UPDATE SET
                    goal=excluded.goal,
                    status=excluded.status,
                    entry_point=excluded.entry_point,
                    engine=excluded.engine,
                    pause_reason=excluded.pause_reason,
                    token_usage=excluded.token_usage,
                    started_at=excluded.started_at,
                    ended_at=excluded.ended_at,
                    final_verdict=excluded.final_verdict,
                    summary=excluded.summary,
                    step_count=excluded.step_count",
                params![
                    run.run_id,
                    run.goal,
                    run.status,
                    run.entry_point,
                    run.engine,
                    run.pause_reason,
                    run.token_usage,
                    run.started_at,
                    run.ended_at,
                    run.final_verdict,
                    run.summary,
                    run.step_count,
                ],
            )?;
            Ok(())
        })
    }

    /// Mark a run as finished.
    pub fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        final_verdict: Option<&str>,
        summary: Option<&str>,
        step_count: i64,
        ended_at: &str,
    ) -> Result<(), rusqlite::Error> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE runs SET status=?2, final_verdict=?3, summary=?4, step_count=?5, ended_at=?6
                 WHERE run_id=?1",
                params![run_id, status, final_verdict, summary, step_count, ended_at],
            )?;
            Ok(())
        })
    }

    /// Mark a run paused awaiting human intervention (`paused_human`).
    pub fn pause_run(&self, run_id: &str, reason: &str) -> Result<(), rusqlite::Error> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE runs SET status='paused_human', pause_reason=?1 WHERE run_id=?2",
                params![reason, run_id],
            )?;
            Ok(())
        })
    }

    /// Clear `pause_reason` and transition a run back to `running`.
    pub fn resume_run_status(&self, run_id: &str) -> Result<usize, rusqlite::Error> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE runs SET status='running', pause_reason=NULL WHERE run_id=?1",
                params![run_id],
            )
        })
    }

    /// Persist cumulative `token_usage` for a run.
    pub fn set_run_token_usage(
        &self,
        run_id: &str,
        token_usage: i64,
    ) -> Result<(), rusqlite::Error> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE runs SET token_usage=?1 WHERE run_id=?2",
                params![token_usage, run_id],
            )?;
            Ok(())
        })
    }

    /// Insert or replace a step record.
    pub fn upsert_step(&self, step: &RunStepRow) -> Result<(), rusqlite::Error> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO run_steps (run_id, step_idx, ts, action_type, action_json, target_desc, verdict, change_summary, error_code, screenshot_path, observation_digest, timings_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(run_id, step_idx) DO UPDATE SET
                    ts=excluded.ts,
                    action_type=excluded.action_type,
                    action_json=excluded.action_json,
                    target_desc=excluded.target_desc,
                    verdict=excluded.verdict,
                    change_summary=excluded.change_summary,
                    error_code=excluded.error_code,
                    screenshot_path=excluded.screenshot_path,
                    observation_digest=excluded.observation_digest,
                    timings_json=excluded.timings_json",
                params![
                    step.run_id,
                    step.step_idx,
                    step.ts,
                    step.action_type,
                    step.action_json,
                    step.target_desc,
                    step.verdict,
                    step.change_summary,
                    step.error_code,
                    step.screenshot_path,
                    step.observation_digest,
                    step.timings_json,
                ],
            )?;
            Ok(())
        })
    }

    /// List recent runs, newest first.
    pub fn list_runs(&self, limit: usize) -> Result<Vec<RunRow>, rusqlite::Error> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT run_id, goal, status, entry_point, engine, pause_reason, token_usage, started_at, ended_at, final_verdict, summary, step_count
                 FROM runs ORDER BY started_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                Ok(RunRow {
                    run_id: row.get(0)?,
                    goal: row.get(1)?,
                    status: row.get(2)?,
                    entry_point: row.get(3)?,
                    engine: row.get(4)?,
                    pause_reason: row.get(5)?,
                    token_usage: row.get(6)?,
                    started_at: row.get(7)?,
                    ended_at: row.get(8)?,
                    final_verdict: row.get(9)?,
                    summary: row.get(10)?,
                    step_count: row.get(11)?,
                })
            })?;
            rows.collect()
        })
    }

    /// Get a single run by id.
    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRow>, rusqlite::Error> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT run_id, goal, status, entry_point, engine, pause_reason, token_usage, started_at, ended_at, final_verdict, summary, step_count
                 FROM runs WHERE run_id=?1",
                params![run_id],
                |row| {
                    Ok(RunRow {
                        run_id: row.get(0)?,
                        goal: row.get(1)?,
                        status: row.get(2)?,
                        entry_point: row.get(3)?,
                        engine: row.get(4)?,
                        pause_reason: row.get(5)?,
                        token_usage: row.get(6)?,
                        started_at: row.get(7)?,
                        ended_at: row.get(8)?,
                        final_verdict: row.get(9)?,
                        summary: row.get(10)?,
                        step_count: row.get(11)?,
                    })
                },
            )
            .optional()
        })
    }

    /// List steps for a run, ordered by step_idx ascending.
    pub fn list_steps(&self, run_id: &str) -> Result<Vec<RunStepRow>, rusqlite::Error> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT run_id, step_idx, ts, action_type, action_json, target_desc, verdict, change_summary, error_code, screenshot_path, observation_digest, timings_json
                 FROM run_steps WHERE run_id=?1 ORDER BY step_idx ASC",
            )?;
            let rows = stmt.query_map(params![run_id], |row| {
                Ok(RunStepRow {
                    run_id: row.get(0)?,
                    step_idx: row.get(1)?,
                    ts: row.get(2)?,
                    action_type: row.get(3)?,
                    action_json: row.get(4)?,
                    target_desc: row.get(5)?,
                    verdict: row.get(6)?,
                    change_summary: row.get(7)?,
                    error_code: row.get(8)?,
                    screenshot_path: row.get(9)?,
                    observation_digest: row.get(10)?,
                    timings_json: row.get(11)?,
                })
            })?;
            rows.collect()
        })
    }

    /// Get recent step summaries for hot-context injection. Returns the last
    /// `limit` steps as compact `(step_idx, action_type, verdict, change_summary)`.
    pub fn recent_step_summaries(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<StepSummaryRow>, rusqlite::Error> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT step_idx, action_type, verdict, change_summary
                 FROM run_steps WHERE run_id=?1 ORDER BY step_idx DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![run_id, limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            let mut v: Vec<_> = rows.collect::<Result<_, _>>()?;
            v.reverse();
            Ok(v)
        })
    }

    /// Upsert a task-scoped KV entry.
    pub fn kv_put(&self, namespace: &str, key: &str, value: &Value) -> Result<(), rusqlite::Error> {
        let now = chrono::Utc::now().to_rfc3339();
        let value_json = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO task_kv (namespace, key, value_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(namespace, key) DO UPDATE SET value_json=excluded.value_json, updated_at=excluded.updated_at",
                params![namespace, key, value_json, now],
            )?;
            Ok(())
        })
    }

    /// Get a task-scoped KV entry.
    pub fn kv_get(&self, namespace: &str, key: &str) -> Result<Option<Value>, rusqlite::Error> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value_json FROM task_kv WHERE namespace=?1 AND key=?2",
                    params![namespace, key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
        })
    }

    /// Record or bump an element cache hit.
    pub fn element_cache_upsert(
        &self,
        scope_key: &str,
        element_ref: &str,
        selector_hint: &str,
    ) -> Result<(), rusqlite::Error> {
        let now = chrono::Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO element_cache (scope_key, element_ref, selector_hint, last_seen_at, hit_count)
                 VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT(scope_key, element_ref) DO UPDATE SET
                    selector_hint=excluded.selector_hint,
                    last_seen_at=excluded.last_seen_at,
                    hit_count=element_cache.hit_count + 1",
                params![scope_key, element_ref, selector_hint, now],
            )?;
            Ok(())
        })
    }

    /// Lookup a cached element selector hint.
    pub fn element_cache_get(
        &self,
        scope_key: &str,
        element_ref: &str,
    ) -> Result<Option<String>, rusqlite::Error> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT selector_hint FROM element_cache WHERE scope_key=?1 AND element_ref=?2",
                params![scope_key, element_ref],
                |row| row.get(0),
            )
            .optional()
        })
    }
}

/// Classify an action into a stable short type string for storage.
pub fn action_type(action: &Action) -> &'static str {
    match action {
        Action::Screenshot => "screenshot",
        Action::Zoom { .. } => "zoom",
        Action::Click { .. } => "click",
        Action::Move { .. } => "move",
        Action::Drag { .. } => "drag",
        Action::Type { .. } => "type",
        Action::Key { .. } => "key",
        Action::Scroll { .. } => "scroll",
        Action::Wait { .. } => "wait",
        Action::RunCommand { .. } => "run_command",
        Action::InvokeElement { .. } => "invoke_element",
        Action::SetElementValue { .. } => "set_element_value",
        Action::CallUser { .. } => "call_user",
        Action::Done { .. } => "done",
        Action::Fail { .. } => "fail",
    }
}

/// Only cache self-healing selectors for unique DOM hits (`match_count == 1`),
/// excluding `<canvas>` nodes and cross-origin `<iframe>`s whose internal structure
/// cannot be reliably replayed by selector hints.
pub fn is_cacheable_selector_hit(tag: &str, cross_origin_iframe: bool, match_count: usize) -> bool {
    match_count == 1
        && !cross_origin_iframe
        && !tag.trim().eq_ignore_ascii_case("canvas")
        && !tag.trim().is_empty()
}

/// Build a compact target description for a step.
pub fn target_desc(action: &Action) -> Option<String> {
    match action {
        Action::Click { at, .. } => Some(format!("({}, {})", at.x, at.y)),
        Action::Move { to } => Some(format!("({}, {})", to.x, to.y)),
        Action::Drag { from, to } => {
            Some(format!("({}, {})->({}, {})", from.x, from.y, to.x, to.y))
        }
        Action::Type { text, .. } => {
            let preview: String = text.chars().take(80).collect();
            Some(preview)
        }
        Action::Key { combo } => Some(combo.clone()),
        Action::Scroll { at, dx, dy } => Some(format!("({}, {}) dx={} dy={}", at.x, at.y, dx, dy)),
        Action::RunCommand { command, .. } => {
            let preview: String = command.chars().take(120).collect();
            Some(preview)
        }
        Action::InvokeElement { window_id, index } => Some(format!("win={window_id} elem={index}")),
        Action::SetElementValue {
            window_id,
            index,
            text,
        } => {
            let preview: String = text.chars().take(60).collect();
            Some(format!("win={window_id} elem={index} text={preview:?}"))
        }
        _ => None,
    }
}

/// Convert a `StepRecord` into a `RunStepRow` for persistence.
pub fn step_row_from_record(
    run_id: &str,
    record: &StepRecord,
    verdict: &str,
    screenshot_path: Option<String>,
) -> RunStepRow {
    step_row_from_record_with_timings(run_id, record, verdict, screenshot_path, None)
}

/// Convert a `StepRecord` and optional five-stage [`StepTimings`] into a
/// `RunStepRow` for persistence into `run_steps.timings_json`.
pub fn step_row_from_record_with_timings(
    run_id: &str,
    record: &StepRecord,
    verdict: &str,
    screenshot_path: Option<String>,
    timings: Option<&StepTimings>,
) -> RunStepRow {
    RunStepRow {
        run_id: run_id.to_string(),
        step_idx: record.index as i64,
        ts: record.at.to_rfc3339(),
        action_type: action_type(&record.action).to_string(),
        action_json: serde_json::to_string(&record.action).unwrap_or_else(|_| "{}".to_string()),
        target_desc: target_desc(&record.action),
        verdict: verdict.to_string(),
        change_summary: record.note.clone(),
        error_code: None,
        screenshot_path,
        observation_digest: None,
        timings_json: timings.map(StepTimings::to_json_string),
    }
}

/// Compact step summary tuple: `(step_idx, action_type, verdict, change_summary)`.
pub type StepSummaryRow = (i64, String, String, Option<String>);

/// Build a compact hot-context summary from recent step rows.
/// This is intended to be injected into prompts instead of full history.
pub fn hot_context_summary(steps: &[StepSummaryRow]) -> String {
    if steps.is_empty() {
        return String::new();
    }
    let mut out = String::from("Recent steps (compact):\n");
    for (idx, action_type, verdict, change) in steps {
        let change = change.as_deref().unwrap_or("");
        let change: String = change.chars().take(120).collect();
        if change.is_empty() {
            out.push_str(&format!("- #{} {} [{}]\n", idx, action_type, verdict));
        } else {
            out.push_str(&format!(
                "- #{} {} [{}] {}\n",
                idx, action_type, verdict, change
            ));
        }
    }
    out
}

/// Migrate a legacy `steps.jsonl` + `outcome.json` run directory into SQLite.
/// Returns `Ok(true)` if newly migrated, `Ok(false)` if skipped (already present
/// or not a run directory).
pub fn migrate_legacy_run_dir(db: &StateDb, run_dir: &Path) -> Result<bool, String> {
    let run_id = run_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();

    // Skip if already present.
    if db.get_run(&run_id).map_err(|e| e.to_string())?.is_some() {
        return Ok(false);
    }

    let outcome_path = run_dir.join("outcome.json");
    let steps_path = run_dir.join("steps.jsonl");
    if !outcome_path.exists() && !steps_path.exists() {
        return Ok(false);
    }

    let (goal, status, summary, step_count, started_at, ended_at) = if outcome_path.exists() {
        let raw = std::fs::read_to_string(&outcome_path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let goal = v
            .get("task")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let summary = v
            .get("outcome")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        let step_count = v.get("steps").and_then(|x| x.as_u64()).unwrap_or(0) as i64;
        let status = summary
            .as_deref()
            .map(|s| {
                if s.starts_with("completed") {
                    "completed"
                } else if s.starts_with("failed") {
                    "failed"
                } else if s.starts_with("dry-run") {
                    "dry_run"
                } else {
                    "stopped"
                }
            })
            .unwrap_or("unknown")
            .to_string();
        let ts = std::fs::metadata(&outcome_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(chrono::DateTime::<chrono::Utc>::from)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        (goal, status, summary, step_count, ts.clone(), Some(ts))
    } else {
        let ts = chrono::Utc::now().to_rfc3339();
        (String::new(), "unknown".to_string(), None, 0i64, ts, None)
    };

    let run = RunRow {
        run_id: run_id.clone(),
        goal,
        status,
        entry_point: "legacy".to_string(),
        engine: String::new(),
        pause_reason: None,
        token_usage: 0,
        started_at,
        ended_at,
        final_verdict: summary.clone(),
        summary,
        step_count,
    };
    db.upsert_run(&run).map_err(|e| e.to_string())?;

    if steps_path.exists() {
        let raw = std::fs::read_to_string(&steps_path).map_err(|e| e.to_string())?;
        for (i, line) in raw.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(i as u64) as i64;
            let action = v.get("action").cloned().unwrap_or(Value::Null);
            let action_type_name = infer_action_type(&action);
            let ts = v
                .get("at")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let note = v
                .get("note")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let step = RunStepRow {
                run_id: run_id.clone(),
                step_idx: idx,
                ts,
                action_type: action_type_name,
                action_json: serde_json::to_string(&action).unwrap_or_else(|_| "{}".to_string()),
                target_desc: None,
                verdict: "unverifiable".to_string(),
                change_summary: note,
                error_code: None,
                screenshot_path: None,
                observation_digest: None,
                timings_json: None,
            };
            let _ = db.upsert_step(&step);
        }
    }

    Ok(true)
}

fn infer_action_type(action: &Value) -> String {
    // `cua_core::Action` uses `#[serde(tag = "kind", rename_all = "snake_case")]`,
    // while `BrowserAction` uses `#[serde(tag = "action", rename_all = "snake_case")]`.
    for tag in ["kind", "action", "type"] {
        if let Some(t) = action.get(tag).and_then(|v| v.as_str()) {
            return t.to_string();
        }
    }
    if let Some(obj) = action.as_object() {
        if let Some((k, _)) = obj.iter().next() {
            return camel_to_snake(k);
        }
    }
    "unknown".to_string()
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Scan a `.runs` root and migrate any legacy run dirs not yet in the DB.
/// Best-effort; returns number of runs newly migrated.
pub fn migrate_legacy_runs_root(db: &StateDb, runs_root: &Path) -> usize {
    let mut migrated = 0usize;
    let entries = match std::fs::read_dir(runs_root) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if matches!(migrate_legacy_run_dir(db, &path), Ok(true)) {
            migrated += 1;
        }
    }
    migrated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Point, StepRecord};

    fn temp_db(name: &str) -> (std::path::PathBuf, StateDb) {
        let dir =
            std::env::temp_dir().join(format!("cua-state-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.db");
        let db = StateDb::open(&path).unwrap();
        (dir, db)
    }

    #[test]
    fn upsert_and_list_runs() {
        let (dir, db) = temp_db("runs");
        let run = RunRow {
            run_id: "r1".into(),
            goal: "test".into(),
            status: "running".into(),
            entry_point: "run_task".into(),
            engine: "vision".into(),
            pause_reason: None,
            token_usage: 0,
            started_at: "2026-01-01T00:00:00Z".into(),
            ended_at: None,
            final_verdict: None,
            summary: None,
            step_count: 0,
        };
        db.upsert_run(&run).unwrap();
        let runs = db.list_runs(10).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "r1");
        db.finish_run(
            "r1",
            "completed",
            Some("ok"),
            Some("completed: ok"),
            3,
            "2026-01-01T00:01:00Z",
        )
        .unwrap();
        let run = db.get_run("r1").unwrap().unwrap();
        assert_eq!(run.status, "completed");
        assert_eq!(run.step_count, 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn upsert_and_query_steps() {
        let (dir, db) = temp_db("steps");
        let run = RunRow {
            run_id: "r2".into(),
            goal: "g".into(),
            status: "running".into(),
            entry_point: "run_task".into(),
            engine: "vision".into(),
            pause_reason: None,
            token_usage: 0,
            started_at: "2026-01-01T00:00:00Z".into(),
            ended_at: None,
            final_verdict: None,
            summary: None,
            step_count: 0,
        };
        db.upsert_run(&run).unwrap();
        let rec = StepRecord::new(
            0,
            Action::Click {
                at: Point::new(1, 2),
                button: Default::default(),
                double: false,
            },
        );
        let row = step_row_from_record("r2", &rec, "unverifiable", None);
        db.upsert_step(&row).unwrap();
        let steps = db.list_steps("r2").unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].action_type, "click");
        let recent = db.recent_step_summaries("r2", 5).unwrap();
        assert_eq!(recent.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn kv_roundtrip() {
        let (dir, db) = temp_db("kv");
        db.kv_put("ns", "k", &serde_json::json!({"a": 1})).unwrap();
        let v = db.kv_get("ns", "k").unwrap().unwrap();
        assert_eq!(v["a"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_context_compact() {
        let steps = vec![
            (
                1i64,
                "click".to_string(),
                "changed".to_string(),
                Some("ok".to_string()),
            ),
            (2i64, "type".to_string(), "unverifiable".to_string(), None),
        ];
        let s = hot_context_summary(&steps);
        assert!(s.contains("#1 click [changed] ok"));
        assert!(s.contains("#2 type [unverifiable]"));
    }

    #[test]
    fn infer_action_type_reads_kind_and_action_tags() {
        assert_eq!(
            infer_action_type(&serde_json::json!({"kind": "click", "at": {"x": 1, "y": 2}})),
            "click"
        );
        assert_eq!(
            infer_action_type(&serde_json::json!({"action": "navigate", "url": "https://a.com"})),
            "navigate"
        );
        assert_eq!(
            infer_action_type(&serde_json::json!({"type": "type", "text": "hi"})),
            "type"
        );
    }

    #[test]
    fn migrate_legacy_runs_root_counts_only_newly_migrated_runs() {
        let dir = std::env::temp_dir().join(format!("cua-state-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("runs");
        std::fs::create_dir_all(root.join("empty-dir")).unwrap();
        std::fs::create_dir_all(root.join("run-1")).unwrap();
        std::fs::write(
            root.join("run-1").join("outcome.json"),
            r#"{"task":"t","outcome":"completed: ok","steps":1}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("run-1").join("steps.jsonl"),
            r#"{"index":0,"at":"2026-01-01T00:00:00Z","action":{"kind":"click","at":{"x":1,"y":2}},"note":"executed"}"#,
        )
        .unwrap();

        let db = StateDb::open(&dir.join("state.db")).unwrap();
        assert_eq!(migrate_legacy_runs_root(&db, &root), 1);
        assert_eq!(migrate_legacy_runs_root(&db, &root), 0);
        let steps = db.list_steps("run-1").unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].action_type, "click");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_and_resume_run_status_roundtrip() {
        let dir = std::env::temp_dir().join(format!("cua-state-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = StateDb::open(&dir.join("state.db")).unwrap();
        db.upsert_run(&RunRow {
            run_id: "run-p".into(),
            goal: "login".into(),
            status: "running".into(),
            entry_point: "browser_task".into(),
            engine: "browser".into(),
            pause_reason: None,
            token_usage: 0,
            started_at: "2026-01-01T00:00:00Z".into(),
            ended_at: None,
            final_verdict: None,
            summary: None,
            step_count: 0,
        })
        .unwrap();
        db.pause_run("run-p", "captcha").unwrap();
        let row = db.get_run("run-p").unwrap().unwrap();
        assert_eq!(row.status, "paused_human");
        assert_eq!(row.pause_reason.as_deref(), Some("captcha"));
        db.resume_run_status("run-p").unwrap();
        let resumed = db.get_run("run-p").unwrap().unwrap();
        assert_eq!(resumed.status, "running");
        assert!(resumed.pause_reason.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cacheable_selector_hit_excludes_canvas_iframe_and_multi_match() {
        assert!(is_cacheable_selector_hit("button", false, 1));
        assert!(is_cacheable_selector_hit("INPUT", false, 1));
        assert!(!is_cacheable_selector_hit("canvas", false, 1));
        assert!(!is_cacheable_selector_hit("CANVAS", false, 1));
        assert!(is_cacheable_selector_hit("iframe", false, 1));
        assert!(!is_cacheable_selector_hit("iframe", true, 1));
        assert!(!is_cacheable_selector_hit("button", true, 1));
        assert!(!is_cacheable_selector_hit("button", false, 0));
        assert!(!is_cacheable_selector_hit("button", false, 2));
    }

    #[test]
    fn step_timings_roundtrip_and_idempotent_migration() {
        let dir = std::env::temp_dir().join(format!("cua-hub-test-timings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db_path = dir.join("state.db");
        let db = StateDb::open(&db_path).expect("open db");
        let timings = StepTimings {
            resolve_ms: 4,
            capture_ms: 5,
            inject_ms: 12,
            settle_ms: 15,
            verify_ms: 2,
        };
        assert_eq!(timings.total_ms(), 38);
        db.upsert_step(&RunStepRow {
            run_id: "run-t".into(),
            step_idx: 0,
            ts: "2026-12-16T00:00:00Z".into(),
            action_type: "click".into(),
            action_json: "{}".into(),
            target_desc: Some("Save".into()),
            verdict: "changed".into(),
            change_summary: None,
            error_code: None,
            screenshot_path: None,
            observation_digest: None,
            timings_json: Some(timings.to_json_string()),
        })
        .expect("upsert step with timings");

        // Re-open to verify idempotent ALTER TABLE migration & persistence.
        let db2 = StateDb::open(&db_path).expect("reopen db");
        let rows = db2.list_steps("run-t").expect("list steps");
        assert_eq!(rows.len(), 1);
        let parsed: StepTimings =
            serde_json::from_str(rows[0].timings_json.as_deref().expect("timings_json"))
                .expect("valid timings json");
        assert_eq!(parsed, timings);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
