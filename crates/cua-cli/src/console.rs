//! Local web console: live screen preview, cursor/screen info, background
//! job control, SQLite run/step inspection, and Antigravity-style HITL
//! pause/resume controls. Bound to loopback by default; if `CUA_HUB_MCP_TOKEN`
//! is set the same bearer token is required (query `?token=` or Authorization header).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Result};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

#[derive(Clone)]
struct ConsoleState {
    token: Option<String>,
    custom_db: Option<Arc<cua_core::state::StateDb>>,
    runs_root: PathBuf,
}

impl ConsoleState {
    fn new(token: Option<String>) -> Self {
        Self {
            token,
            custom_db: None,
            runs_root: PathBuf::from("data/runs"),
        }
    }

    fn db(&self) -> Option<&cua_core::state::StateDb> {
        if let Some(ref custom) = self.custom_db {
            Some(custom.as_ref())
        } else {
            cua_core::state::global_db()
        }
    }
}

pub async fn serve(bind: &str) -> Result<()> {
    let host = bind.rsplit_once(':').map(|(h, _)| h).unwrap_or(bind);
    let local = matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    let token = std::env::var("CUA_HUB_MCP_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());
    if !local && token.is_none() {
        bail!("refusing to bind console on {host} without CUA_HUB_MCP_TOKEN");
    }

    let state = ConsoleState::new(token);
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|e| anyhow::anyhow!("bind {bind}: {e}"))?;
    eprintln!("console: http://{bind}/?token=<your-token-if-set>");
    axum::serve(listener, app)
        .await
        .map_err(|e| anyhow::anyhow!("console server: {e}"))?;
    Ok(())
}

fn build_router(state: ConsoleState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/state", get(state_handler))
        .route("/frame.jpg", get(frame))
        .route("/run", post(run_task))
        .route("/jobs/{id}/cancel", post(cancel))
        .route("/api/runs", get(api_runs))
        .route("/api/runs/{id}/steps", get(api_run_steps))
        .route("/api/runs/{id}/resume", post(api_run_resume))
        .route("/api/runs/{id}/cancel", post(api_run_cancel))
        .route("/mcp", post(mcp_rpc))
        .route("/health", get(|| async { "ok" }))
        .with_state(state)
}

fn authorized(state: &ConsoleState, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
    let Some(expected) = &state.token else {
        return true;
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v == format!("Bearer {expected}"))
        .unwrap_or(false);
    let from_query = query.get("token").map(|v| v == expected).unwrap_or(false);
    bearer || from_query
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn state_handler(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    let screen = cua_io::primary_display_metrics().ok().map(|c| {
        json!({
            "width": c.width,
            "height": c.height,
            "origin": { "x": c.origin.0, "y": c.origin.1 },
            "scale_factor": c.scale_factor,
        })
    });
    let cursor = cua_io::cursor_position()
        .ok()
        .map(|(x, y)| json!({ "x": x, "y": y }));
    Json(json!({
        "screen": screen,
        "dpi": cua_io::dpi_scale(),
        "cursor": cursor,
        "jobs": crate::jobs::snapshot(),
    }))
    .into_response()
}

async fn run_task(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    match crate::mcp::run_options_from_args(&body) {
        Ok(opts) => {
            let id = crate::jobs::start(opts);
            Json(json!({ "job_id": id, "status": "running" })).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(e)).into_response(),
    }
}

/// MCP endpoint hosted by the console process, so agent-started jobs show up
/// in the same UI (jobs are in-process state).
async fn mcp_rpc(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(request): Json<Value>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    match crate::mcp::handle_request(request).await {
        Some(response) => Json(response).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn frame(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    match cua_io::observe_fast(1280, 70) {
        Ok(frame) => (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            frame.observation.image,
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn cancel(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    match crate::jobs::cancel(&id) {
        Some(status) => Json(json!({ "job_id": id, "status": status })).into_response(),
        None => (StatusCode::NOT_FOUND, "unknown job").into_response(),
    }
}

async fn api_runs(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let Some(db) = state.db() else {
        return Json(json!({ "runs": [] })).into_response();
    };
    match db.list_runs(limit) {
        Ok(runs) => Json(json!({ "runs": runs })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_run_steps(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    let Some(db) = state.db() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "state db unavailable").into_response();
    };
    match db.list_steps(&id) {
        Ok(steps) => Json(json!({ "run_id": id, "steps": steps })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn clear_pause_file(runs_root: &Path, id: &str) {
    if !id.is_empty()
        && !id.contains(['/', '\\', '.'])
        && runs_root.join(id).join("pause.json").exists()
    {
        let _ = std::fs::remove_file(runs_root.join(id).join("pause.json"));
    }
}

async fn api_run_resume(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    clear_pause_file(&state.runs_root, &id);
    let Some(db) = state.db() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "state db unavailable").into_response();
    };
    match db.resume_run_status(&id) {
        Ok(0) => (StatusCode::NOT_FOUND, "unknown run_id").into_response(),
        Ok(_) => {
            Json(json!({ "run_id": id, "status": "running", "resumed": true })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_run_cancel(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    let job_status = crate::jobs::cancel(&id);
    clear_pause_file(&state.runs_root, &id);
    if !id.is_empty() && !id.contains(['/', '\\', '.']) && state.runs_root.join(&id).is_dir() {
        let _ = std::fs::write(state.runs_root.join(&id).join("CANCEL"), b"cancelled");
    }
    if let Some(db) = state.db() {
        let ended_at = chrono::Utc::now().to_rfc3339();
        let _ = db.finish_run(
            &id,
            "cancelled",
            Some("cancelled via console"),
            Some("cancelled via console"),
            0,
            &ended_at,
        );
    }
    Json(json!({
        "run_id": id,
        "status": job_status.unwrap_or_else(|| "cancelled".into()),
    }))
    .into_response()
}

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="zh">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>cua-hub console</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body { margin: 0; font: 14px/1.45 system-ui, sans-serif; background: #0d1117; color: #c9d1d9; }
  header { display: flex; gap: 16px; align-items: baseline; padding: 12px 18px; border-bottom: 1px solid #30363d; }
  header h1 { font-size: 16px; margin: 0; color: #58a6ff; }
  header span { color: #8b949e; }
  .banner { display: none; margin: 12px 16px 0; padding: 12px 14px; border-radius: 8px; background: #3b2300; border: 1px solid #d29922; color: #f0f6fc; align-items: center; justify-content: space-between; gap: 12px; }
  .banner.show { display: flex; }
  .banner button { border: 0; border-radius: 4px; padding: 6px 12px; cursor: pointer; font-weight: 600; }
  .banner .resume { background: #238636; color: #fff; }
  .banner .abort { background: #da3633; color: #fff; margin-left: 6px; }
  main { display: grid; grid-template-columns: minmax(0, 1fr) 390px; gap: 16px; padding: 16px; }
  .screen { background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 8px; }
  .screen img { width: 100%; display: block; border-radius: 4px; background: #000; }
  aside { display: flex; flex-direction: column; gap: 12px; }
  section { background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 12px; }
  h2 { font-size: 13px; margin: 0 0 8px; color: #8b949e; text-transform: uppercase; letter-spacing: .04em; }
  .job { border-top: 1px solid #30363d; padding: 8px 0; }
  .job:first-of-type { border-top: 0; }
  .job .task { color: #e6edf3; }
  .job .meta { color: #8b949e; font-size: 12px; }
  .job button { margin-top: 6px; background: #21262d; color: #c9d1d9; border: 1px solid #30363d; border-radius: 4px; padding: 3px 8px; cursor: pointer; font-size: 12px; }
  .job button.danger { color: #f85149; }
  .job button:disabled { color: #8b949e; cursor: default; }
  .steps { margin-top: 6px; padding: 6px 8px; background: #0d1117; border-radius: 4px; font-size: 12px; max-height: 160px; overflow-y: auto; }
  .badge { display: inline-block; padding: 1px 6px; border-radius: 10px; font-size: 11px; background: #21262d; }
  .badge.paused_human { background: #9e6a03; color: #fff; }
  .badge.completed { background: #1f6feb; color: #fff; }
  .badge.failed { background: #8e1519; color: #fff; }
  code { color: #7ee787; }
</style>
</head>
<body>
<header><h1>cua-hub console</h1><span id="screen">屏幕信息加载中…</span><span id="cursor"></span></header>
<div id="pauseBanner" class="banner">
  <div><strong>等待人工介入 (paused_human):</strong> <span id="pauseText"></span></div>
  <div>
    <button id="pauseResumeBtn" class="resume">已处理，继续执行 (Resume)</button>
    <button id="pauseCancelBtn" class="abort">终止 (Cancel)</button>
  </div>
</div>
<main>
  <div class="screen"><img id="frame" alt="live screen"></div>
  <aside>
    <section><h2>启动任务</h2>
      <textarea id="taskText" rows="3" placeholder="例如：打开记事本输入 hello" style="width:100%;background:#0d1117;color:#c9d1d9;border:1px solid #30363d;border-radius:4px;padding:6px"></textarea>
      <div style="display:flex;gap:8px;margin-top:8px;align-items:center;flex-wrap:wrap">
        <select id="engine" style="background:#0d1117;color:#c9d1d9;border:1px solid #30363d;border-radius:4px;padding:4px">
          <option value="">自动</option><option value="vision">vision</option>
          <option value="code">code</option><option value="browser">browser</option>
        </select>
        <label style="font-size:12px;color:#8b949e;display:flex;align-items:center;gap:4px">
          <input type="checkbox" id="yesFlag"> 自动确认 (--yes)
        </label>
        <button id="runBtn" style="background:#238636;color:#fff;border:0;border-radius:4px;padding:4px 12px;cursor:pointer;margin-left:auto">启动</button>
      </div>
      <div id="runMsg" class="meta"></div>
    </section>
    <section><h2>后台任务</h2><div id="jobs">暂无任务</div></section>
    <section><h2>历史运行 (SQLite Runs)</h2><div id="runs">暂无记录</div></section>
    <section><h2>说明</h2>
      <p>画面每 800ms 刷新一次，来源为主屏 JPEG 缩略图。</p>
      <p>遇到 CAPTCHA、登录/2FA 或付款拦截会自动进入 <code>paused_human</code> 等待人工接管。</p>
      <p>命令行：<code>cua-hub console --bind 127.0.0.1:8787</code></p>
    </section>
  </aside>
</main>
<script>
const token = new URLSearchParams(location.search).get('token') || '';
const qs = token ? `?token=${encodeURIComponent(token)}` : '';
const img = document.getElementById('frame');
const screenEl = document.getElementById('screen');
const cursorEl = document.getElementById('cursor');
const jobsEl = document.getElementById('jobs');
const runsEl = document.getElementById('runs');
const pauseBanner = document.getElementById('pauseBanner');
const pauseText = document.getElementById('pauseText');
let pausedRunId = null;

function refreshFrame() { img.src = `/frame.jpg${qs}${qs ? '&' : '?'}t=${Date.now()}`; }
setInterval(refreshFrame, 800);
refreshFrame();

async function refreshState() {
  try {
    const r = await fetch(`/state${qs}`);
    if (r.ok) {
      const s = await r.json();
      if (s.screen) screenEl.textContent = `主屏 ${s.screen.width}x${s.screen.height} · DPI ${s.dpi}`;
      if (s.cursor) cursorEl.textContent = `光标 (${s.cursor.x}, ${s.cursor.y})`;
      renderJobs(s.jobs || []);
    }
    const rr = await fetch(`/api/runs${qs}${qs ? '&' : '?'}limit=20`);
    if (rr.ok) {
      const data = await rr.json();
      renderRuns(data.runs || []);
    }
  } catch (e) {}
}

function renderJobs(jobs) {
  if (!jobs.length) { jobsEl.textContent = '暂无任务'; return; }
  jobsEl.innerHTML = '';
  for (const j of jobs) {
    const div = document.createElement('div');
    div.className = 'job';
    const summary = j.summary ? ` — ${escapeHtml(String(j.summary)).slice(0, 120)}` : '';
    div.innerHTML = `<div class="task">${escapeHtml(j.task || '')}</div>
      <div class="meta">${escapeHtml(j.status || '')} · ${j.steps} 步${summary}</div>`;
    if (j.status === 'running') {
      const btn = document.createElement('button');
      btn.className = 'danger';
      btn.textContent = '取消';
      btn.onclick = async () => {
        btn.disabled = true;
        await fetch(`/jobs/${encodeURIComponent(j.job_id)}/cancel${qs}`, { method: 'POST' });
        refreshState();
      };
      div.appendChild(btn);
    }
    jobsEl.appendChild(div);
  }
}

function renderRuns(runs) {
  const paused = runs.find((r) => r.status === 'paused_human');
  if (paused) {
    pausedRunId = paused.run_id;
    pauseText.textContent = `${paused.run_id}: ${paused.pause_reason || paused.summary || '请完成人机验证/登录'}`;
    pauseBanner.classList.add('show');
  } else {
    pausedRunId = null;
    pauseBanner.classList.remove('show');
  }
  if (!runs.length) { runsEl.textContent = '暂无记录'; return; }
  runsEl.innerHTML = '';
  for (const r of runs) {
    const div = document.createElement('div');
    div.className = 'job';
    const status = r.status || 'unknown';
    div.innerHTML = `<div class="task"><span class="badge ${escapeHtml(status)}">${escapeHtml(status)}</span> ${escapeHtml((r.goal || '').slice(0, 80))}</div>
      <div class="meta">${escapeHtml(r.run_id)} · ${escapeHtml(r.engine || '')} · ${r.step_count || 0} 步 · ${r.token_usage || 0} tok</div>`;
    const btn = document.createElement('button');
    btn.textContent = '查看步骤';
    const stepsBox = document.createElement('div');
    stepsBox.className = 'steps';
    stepsBox.style.display = 'none';
    btn.onclick = async () => {
      if (stepsBox.style.display === 'block') { stepsBox.style.display = 'none'; return; }
      const sr = await fetch(`/api/runs/${encodeURIComponent(r.run_id)}/steps${qs}`);
      if (!sr.ok) return;
      const sd = await sr.json();
      stepsBox.innerHTML = (sd.steps || []).map((st) => `#${st.step_idx} ${escapeHtml(st.action_type)} [${escapeHtml(st.verdict)}] ${escapeHtml((st.change_summary || '').slice(0, 90))}`).join('<br>') || '(无步骤)';
      stepsBox.style.display = 'block';
    };
    div.appendChild(btn);
    div.appendChild(stepsBox);
    runsEl.appendChild(div);
  }
}

document.getElementById('pauseResumeBtn').onclick = async () => {
  if (!pausedRunId) return;
  await fetch(`/api/runs/${encodeURIComponent(pausedRunId)}/resume${qs}`, { method: 'POST' });
  refreshState();
};
document.getElementById('pauseCancelBtn').onclick = async () => {
  if (!pausedRunId) return;
  await fetch(`/api/runs/${encodeURIComponent(pausedRunId)}/cancel${qs}`, { method: 'POST' });
  refreshState();
};

function escapeHtml(s) {
  return s.replace(/[&<>"']/g, (c) => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}

document.getElementById('runBtn').onclick = async () => {
  const task = document.getElementById('taskText').value.trim();
  if (!task) return;
  const engine = document.getElementById('engine').value;
  const yes = document.getElementById('yesFlag').checked;
  const msg = document.getElementById('runMsg');
  msg.textContent = '启动中…';
  try {
    const payload = engine ? { task, engine, yes } : { task, yes };
    const r = await fetch(`/run${qs}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    const j = await r.json();
    msg.textContent = j.job_id ? `已启动 ${j.job_id}` : `失败：${JSON.stringify(j).slice(0, 120)}`;
    refreshState();
  } catch (e) {
    msg.textContent = `失败：${e}`;
  }
};

setInterval(refreshState, 1000);
refreshState();
</script>
</body>
</html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn api_runs_steps_resume_and_cancel_roundtrip() {
        let dir = std::env::temp_dir().join(format!("cua-console-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Arc::new(cua_core::state::StateDb::open(&dir.join("state.db")).unwrap());
        db.upsert_run(&cua_core::state::RunRow {
            run_id: "r1".into(),
            goal: "checkout".into(),
            status: "running".into(),
            entry_point: "browser_task".into(),
            engine: "browser".into(),
            pause_reason: None,
            token_usage: 42,
            started_at: "2026-01-01T00:00:00Z".into(),
            ended_at: None,
            final_verdict: None,
            summary: None,
            step_count: 1,
        })
        .unwrap();
        db.pause_run("r1", "captcha").unwrap();
        db.upsert_step(&cua_core::state::RunStepRow {
            run_id: "r1".into(),
            step_idx: 0,
            ts: "2026-01-01T00:00:01Z".into(),
            action_type: "call_user".into(),
            action_json: "{}".into(),
            target_desc: None,
            verdict: "paused_human".into(),
            change_summary: Some("captcha".into()),
            error_code: None,
            screenshot_path: None,
            observation_digest: None,
            timings_json: None,
        })
        .unwrap();

        let state = ConsoleState {
            token: None,
            custom_db: Some(db.clone()),
            runs_root: dir.join("runs"),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(state)).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let runs: Value = client
            .get(format!("{base}/api/runs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(runs["runs"][0]["status"], "paused_human");

        let steps: Value = client
            .get(format!("{base}/api/runs/r1/steps"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(steps["steps"].as_array().unwrap().len(), 1);

        let resumed: Value = client
            .post(format!("{base}/api/runs/r1/resume"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resumed["status"], "running");
        assert_eq!(db.get_run("r1").unwrap().unwrap().status, "running");

        let cancelled: Value = client
            .post(format!("{base}/api/runs/r1/cancel"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(db.get_run("r1").unwrap().unwrap().status, "cancelled");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_exposes_pause_banner_and_runs_controls() {
        assert!(INDEX_HTML.contains("paused_human"));
        assert!(INDEX_HTML.contains("/api/runs"));
        assert!(INDEX_HTML.contains("yesFlag"));
    }
}
