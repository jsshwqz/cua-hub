//! Adaptive tool intelligence: IME-style vocabulary learning for MCP tools.
//!
//! Like a Chinese input method learns a user's frequent words, phrase collocations
//! and app-specific context, this module continuously learns from real tool calls:
//!
//! - Long-term frequency with exponential time decay (`LONG_HALFLIFE_MS`, 3 days).
//! - Short-term session momentum (`recent` ring with position-decayed weight).
//! - Context / collocation affinity (`transitions` bigram + `contexts` per app/domain).
//! - Task-goal intent matching (decayed `goal_terms` extracted from `run_task`/`start_task`
//!   goals and `recommend`/`discover` queries).
//! - Built-in cold-start lexicon (a gentle prior so a fresh install is useful on turn 1,
//!   gradually dominated by the user's own learned habits).
//!
//! Adaptation is exposed through three channels that do NOT require MCP clients to
//! re-fetch `tools/list` mid-session:
//! 1. `tools/list` for `ToolProfile::Super`: 8 stable base facades + as many top-ranked
//!    atomic tools as fit inside `CUA_HUB_SUPER_BUDGET_CHARS` (default 24,000 chars,
//!    not a fixed tool count).
//! 2. `_next_tools` attached to top-level `tools/call` results under `super`: a tiny
//!    real-time "IME candidate strip" of likely next tools for the current context.
//! 3. `skill(action="discover" | "recommend" | "invoke" | "evolve")` hybrid retrieval,
//!    universal atomic invocation, and explicit self-consolidation.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use super::protocol;
use super::super_tools::{super_tool_defs, SUPER_TOOL_NAMES};

const PROFILE_VERSION: u32 = 1;
const LONG_HALFLIFE_MS: f64 = 3.0 * 24.0 * 3_600_000.0; // 3 days
const GOAL_HALFLIFE_MS: f64 = 30.0 * 60_000.0; // 30 minutes
const FLUSH_INTERVAL_MS: i64 = 2_000;
const RECENT_CAP: usize = 24;
const MAX_TOOLS_TRACKED: usize = 256;
const MAX_CONTEXT_KEYS: usize = 48;
const MAX_CONTEXT_TOOLS: usize = 48;
const MAX_TRANSITION_SOURCES: usize = 128;
const MAX_TRANSITION_TARGETS: usize = 32;

pub const DEFAULT_SUPER_BUDGET_CHARS: usize = 24_000;
pub const MIN_SUPER_BUDGET_CHARS: usize = 9_000;
pub const MAX_SUPER_BUDGET_CHARS: usize = 80_000;

/// Built-in cold-start lexicon: (tool name, gentle prior weight). Personal usage
/// quickly outweighs these values; they only bootstrap a brand-new profile.
const STARTER_PRIOR: &[(&str, f64)] = &[
    ("pointer_control", 2.6),
    ("window_state", 2.8),
    ("capture_screen", 2.2),
    ("invoke_element", 2.5),
    ("set_element_value", 2.1),
    ("accessibility_tree", 2.0),
    ("click", 2.0),
    ("type_text", 2.0),
    ("key", 1.8),
    ("list_windows", 1.8),
    ("focus_window", 1.8),
    ("window_input", 1.6),
];

pub fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn decay_factor(elapsed_ms: i64, half_life_ms: f64) -> f64 {
    if elapsed_ms <= 0 {
        return 1.0;
    }
    0.5_f64.powf(elapsed_ms as f64 / half_life_ms)
}

fn eff_weight(w: f64, last_used_ms: i64, now_ms: i64) -> f64 {
    w * decay_factor(now_ms - last_used_ms, LONG_HALFLIFE_MS)
}

pub fn adaptive_enabled() -> bool {
    match std::env::var("CUA_HUB_ADAPTIVE_TOOLS") {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no" | "disable" | "disabled"
        ),
        Err(_) => true,
    }
}

pub fn super_budget_chars() -> usize {
    std::env::var("CUA_HUB_SUPER_BUDGET_CHARS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_SUPER_BUDGET_CHARS)
        .clamp(MIN_SUPER_BUDGET_CHARS, MAX_SUPER_BUDGET_CHARS)
}

fn default_usage_path() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("CUA_HUB_TOOL_USAGE_PATH") {
        let t = custom.trim();
        if !t.is_empty() {
            return Some(PathBuf::from(t));
        }
    }
    cua_io::control::prefs_path()
        .and_then(|p| p.parent().map(|dir| dir.to_path_buf()))
        .map(|dir| dir.join("tool_usage_profile.json"))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolStat {
    #[serde(default)]
    pub weight: f64,
    #[serde(default)]
    pub success_weight: f64,
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub last_used_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedProfile {
    pub version: u32,
    #[serde(default)]
    pub updated_ms: i64,
    #[serde(default)]
    pub last_app: Option<String>,
    #[serde(default)]
    pub tools: BTreeMap<String, ToolStat>,
    #[serde(default)]
    pub transitions: BTreeMap<String, BTreeMap<String, f64>>,
    #[serde(default)]
    pub contexts: BTreeMap<String, BTreeMap<String, f64>>,
    #[serde(default)]
    pub goal_terms: BTreeMap<String, (f64, i64)>,
    #[serde(default)]
    pub recent: VecDeque<String>,
    #[serde(default)]
    pub last_evolve_pool: Vec<String>,
}

impl Default for PersistedProfile {
    fn default() -> Self {
        Self {
            version: PROFILE_VERSION,
            updated_ms: 0,
            last_app: None,
            tools: BTreeMap::new(),
            transitions: BTreeMap::new(),
            contexts: BTreeMap::new(),
            goal_terms: BTreeMap::new(),
            recent: VecDeque::new(),
            last_evolve_pool: Vec::new(),
        }
    }
}

impl PersistedProfile {
    fn decayed_stat(&self, name: &str, now_ms: i64) -> f64 {
        self.tools
            .get(name)
            .map(|s| eff_weight(s.weight, s.last_used_ms, now_ms))
            .unwrap_or(0.0)
    }

    /// Core score for an atomic tool given current context features.
    fn score_atomic(
        &self,
        name: &str,
        now_ms: i64,
        extra_goal: Option<&BTreeMap<String, f64>>,
    ) -> (f64, &'static str) {
        let prior = STARTER_PRIOR
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, w)| *w)
            .unwrap_or(0.2);

        let stat = self.tools.get(name);
        let freq = stat
            .map(|s| eff_weight(s.weight, s.last_used_ms, now_ms))
            .unwrap_or(0.0);
        let quality = stat
            .map(|s| {
                if s.weight > 0.5 {
                    (s.success_weight / s.weight).clamp(0.5, 1.15)
                } else {
                    1.0
                }
            })
            .unwrap_or(1.0);
        let freq_part = freq.ln_1p() * 2.4 * quality;

        // Recent ring momentum (position-decayed: most recent weighs 1.0).
        let mut recent_score = 0.0;
        for (idx, t) in self.recent.iter().rev().enumerate() {
            if idx >= 12 {
                break;
            }
            if t == name {
                recent_score += (0.78_f64).powi(idx as i32) * 1.6;
            }
        }

        // Collocation (IME phrase pairing) from previous distinct tool.
        let prev = self.recent.iter().rev().find(|t| t.as_str() != name);
        let mut cooc_score = 0.0;
        if let Some(prev) = prev {
            if let Some(map) = self.transitions.get(prev.as_str()) {
                if let Some(&w) = map.get(name) {
                    // Transition weights are compacted at flush; decay gently by age.
                    let last = stat.map(|s| s.last_used_ms).unwrap_or(now_ms);
                    cooc_score = eff_weight(w, last, now_ms).min(20.0).ln_1p() * 1.7;
                }
            }
        }

        // Context affinity (domain + current app bucket).
        let mut ctx_score = 0.0;
        for key in self.current_context_keys() {
            if let Some(map) = self.contexts.get(&key) {
                if let Some(&w) = map.get(name) {
                    ctx_score += (w.min(30.0)).ln_1p() * 0.65;
                }
            }
        }

        // Goal intent overlap (both persisted short-lived goal terms and per-call extra goal).
        let tool_terms = tool_tokens(name);
        let mut goal_score = 0.0;
        let merged_goal = merge_goal_terms(&self.goal_terms, extra_goal, now_ms);
        if !merged_goal.is_empty() {
            let mut hits = 0.0;
            let mut norm = 0.0;
            for (term, (w, ts)) in &merged_goal {
                let weight = w * decay_factor(now_ms - *ts, GOAL_HALFLIFE_MS);
                norm += weight;
                if tool_terms.iter().any(|tt| tt == term) {
                    hits += weight;
                }
            }
            if hits > 0.0 {
                goal_score = (hits / norm.max(1e-6)).sqrt() * 5.0;
            }
        }

        let total = prior * 0.6 + freq_part + recent_score + cooc_score + ctx_score + goal_score;
        let reason = if freq_part > 1.5 && recent_score > 0.8 {
            "habit+recent"
        } else if cooc_score > 1.2 {
            "pairing"
        } else if goal_score > 1.0 {
            "goal-fit"
        } else if ctx_score > 1.0 {
            "context-fit"
        } else if freq_part > 1.0 {
            "frequent"
        } else {
            "prior"
        };
        (total, reason)
    }

    fn current_context_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        if let Some(last) = self.recent.back() {
            keys.push(format!("domain:{}", tool_domain(last)));
        }
        if let Some(app) = &self.last_app {
            keys.push(format!("app:{app}"));
        }
        keys
    }
}

fn merge_goal_terms(
    base: &BTreeMap<String, (f64, i64)>,
    extra: Option<&BTreeMap<String, f64>>,
    now_ms: i64,
) -> BTreeMap<String, (f64, i64)> {
    let mut out = BTreeMap::new();
    for (k, (w, ts)) in base {
        let eff = w * decay_factor(now_ms - *ts, GOAL_HALFLIFE_MS);
        if eff > 0.02 {
            out.insert(k.clone(), (eff, now_ms));
        }
    }
    if let Some(extra) = extra {
        for (k, w) in extra {
            let entry = out.entry(k.clone()).or_insert((0.0, now_ms));
            entry.0 += *w;
            entry.1 = now_ms;
        }
    }
    out
}

pub fn tool_domain(name: &str) -> &'static str {
    if name.starts_with("browser_") || name == "browser" {
        "browser"
    } else if matches!(
        name,
        "window_state"
            | "accessibility_tree"
            | "invoke_element"
            | "invoke_control"
            | "set_element_value"
            | "find_control"
            | "control_state"
            | "set_control_text"
            | "perform_secondary_action"
            | "wait_for_change"
            | "sense"
    ) {
        "ui_tree"
    } else if matches!(
        name,
        "click"
            | "type_text"
            | "key"
            | "move"
            | "drag"
            | "scroll"
            | "mouse_down"
            | "mouse_up"
            | "key_down"
            | "key_up"
            | "capture_screen"
            | "capture_window"
            | "raw"
    ) {
        "pointer_key"
    } else if matches!(
        name,
        "list_windows" | "focus_window" | "launch_app" | "list_apps" | "window_input" | "app_fast"
    ) {
        "window_mgmt"
    } else {
        "task_flow"
    }
}

fn sanitize_app_token(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .take(32)
        .collect();
    if cleaned.len() < 2 || cleaned.chars().all(|c| c.is_ascii_digit()) {
        None
    } else {
        Some(cleaned)
    }
}

/// Split identifiers by underscores/hyphens and camelCase boundaries.
pub fn ident_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
            cur.push(ch);
        } else {
            prev_lower = false;
            if !cur.is_empty() {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur.to_ascii_lowercase());
    }
    tokens.into_iter().filter(|t| t.len() >= 2).collect()
}

/// Tokenize a user/AI query, expanding common Chinese synonyms to English tool keywords.
pub fn query_tokens(query: &str) -> Vec<String> {
    let mut tokens = ident_tokens(query);
    const SYNONYMS: &[(&str, &str)] = &[
        ("截图", "capture screen screenshot"),
        ("截屏", "capture screen screenshot"),
        ("屏幕", "screen capture desktop"),
        ("点击", "click pointer"),
        ("鼠标", "mouse click drag pointer"),
        ("键盘", "key keyboard press"),
        ("按键", "key press keyboard"),
        ("输入", "type text input"),
        ("打字", "type text"),
        ("文本", "text value"),
        ("文字", "text value"),
        ("窗口", "window windows"),
        ("控件", "control element invoke"),
        ("按钮", "button control invoke click"),
        ("焦点", "focus window"),
        ("启动", "launch open start"),
        ("打开", "open launch navigate"),
        ("关闭", "close"),
        ("导航", "navigate url"),
        ("网页", "browser url navigate"),
        ("浏览器", "browser"),
        ("标签", "tab browser"),
        ("剪贴板", "clipboard"),
        ("复制", "clipboard"),
        ("粘贴", "clipboard"),
        ("接管", "pointer control lease"),
        ("人工", "human control pointer"),
        ("权限", "pointer control policy"),
        ("任务", "task run"),
        ("暂停", "pause resume status"),
        ("恢复", "resume run"),
        ("提取", "extract tables links"),
        ("表单", "form fill fields"),
        ("填表", "fill form fields"),
        ("滚动", "scroll"),
        ("拖拽", "drag move"),
        ("拖动", "drag move"),
        ("后台", "window_input input window"),
        ("树", "accessibility tree"),
    ];
    let lower = query.to_ascii_lowercase();
    for (cn, en) in SYNONYMS {
        if lower.contains(cn) {
            for t in en.split_whitespace() {
                tokens.push(t.to_string());
            }
        }
    }
    tokens.sort();
    tokens.dedup();
    tokens
}

fn tool_tokens(name: &str) -> Vec<String> {
    ident_tokens(name)
}

fn stem_simple(tok: &str) -> &str {
    // Light singular/suffix normalization for retrieval matching.
    if tok.len() > 3 && tok.ends_with("s") && !tok.ends_with("ss") {
        &tok[..tok.len() - 1]
    } else {
        tok
    }
}

fn term_matches(term: &str, candidates: &[String]) -> bool {
    let st = stem_simple(term);
    candidates.iter().any(|c| {
        let cc = stem_simple(c);
        cc == st || (st.len() >= 4 && cc.starts_with(st)) || (cc.len() >= 4 && st.starts_with(cc))
    })
}

fn required_params(def: &Value) -> Vec<String> {
    def["inputSchema"]["required"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .take(5)
                .collect()
        })
        .unwrap_or_default()
}

/// Pure data holder so unit tests never touch global state or disk.
pub struct AdaptiveEngine {
    pub data: PersistedProfile,
    path: Option<PathBuf>,
    dirty: bool,
    last_flush_ms: i64,
    // Increments pending for cross-process merge since last successful flush.
    pending_w: BTreeMap<String, f64>,
    pending_s: BTreeMap<String, f64>,
    pending_calls: BTreeMap<String, u64>,
    pending_trans: BTreeMap<(String, String), f64>,
    pending_ctx: BTreeMap<(String, String), f64>,
    recent_since_flush: Vec<String>,
}

impl AdaptiveEngine {
    pub fn in_memory() -> Self {
        Self {
            data: PersistedProfile::default(),
            path: None,
            dirty: false,
            last_flush_ms: 0,
            pending_w: BTreeMap::new(),
            pending_s: BTreeMap::new(),
            pending_calls: BTreeMap::new(),
            pending_trans: BTreeMap::new(),
            pending_ctx: BTreeMap::new(),
            recent_since_flush: Vec::new(),
        }
    }

    pub fn with_path(path: PathBuf) -> Self {
        let data = Self::read_from_disk(&path).unwrap_or_default();
        Self {
            data,
            path: Some(path),
            dirty: false,
            last_flush_ms: unix_now_ms(),
            pending_w: BTreeMap::new(),
            pending_s: BTreeMap::new(),
            pending_calls: BTreeMap::new(),
            pending_trans: BTreeMap::new(),
            pending_ctx: BTreeMap::new(),
            recent_since_flush: Vec::new(),
        }
    }

    fn read_from_disk(path: &Path) -> Option<PersistedProfile> {
        let bytes = std::fs::read(path).ok()?;
        let mut parsed: PersistedProfile = serde_json::from_slice(&bytes).ok()?;
        parsed.version = PROFILE_VERSION;
        Some(parsed)
    }

    pub fn record(&mut self, name: &str, args: &Value, is_error: bool, now_ms: i64) {
        // Only learn from atomic actions: super facades (esp. outer `skill` wrappers)
        // would otherwise break real atomic bigrams into `X -> skill -> Y` chains.
        if name.trim().is_empty() || SUPER_TOOL_NAMES.contains(&name) {
            return;
        }
        // Fold exponential decay since last update before adding the new observation.
        if let Some(stat) = self.data.tools.get_mut(name) {
            let folded = eff_weight(stat.weight, stat.last_used_ms, now_ms);
            let folded_succ = eff_weight(stat.success_weight, stat.last_used_ms, now_ms);
            stat.weight = folded;
            stat.success_weight = folded_succ;
        }
        let entry = self.data.tools.entry(name.to_string()).or_default();
        entry.weight += 1.0;
        if !is_error {
            entry.success_weight += 1.0;
        }
        entry.calls = entry.calls.saturating_add(1);
        entry.last_used_ms = now_ms;

        *self.pending_w.entry(name.to_string()).or_insert(0.0) += 1.0;
        if !is_error {
            *self.pending_s.entry(name.to_string()).or_insert(0.0) += 1.0;
        }
        *self.pending_calls.entry(name.to_string()).or_insert(0) += 1;

        // Bigram collocation: previous distinct tool -> this tool.
        let prev_distinct = self
            .data
            .recent
            .iter()
            .rev()
            .find(|t| t.as_str() != name)
            .cloned();
        if let Some(prev) = prev_distinct {
            let map = self.data.transitions.entry(prev.clone()).or_default();
            let w = map.entry(name.to_string()).or_insert(0.0);
            *w += 1.0;
            *self
                .pending_trans
                .entry((prev, name.to_string()))
                .or_insert(0.0) += 1.0;
        }

        // Context bucket updates: tool domain + active app (from args or inherited).
        let mut ctx_keys = vec![format!("domain:{}", tool_domain(name))];
        let app_from_args = args
            .get("app")
            .and_then(Value::as_str)
            .and_then(sanitize_app_token)
            .or_else(|| {
                args.get("window")
                    .and_then(Value::as_str)
                    .and_then(sanitize_app_token)
            });
        if let Some(app) = app_from_args {
            self.data.last_app = Some(app.clone());
            ctx_keys.push(format!("app:{app}"));
        } else if let Some(app) = &self.data.last_app {
            ctx_keys.push(format!("app:{app}"));
        }
        for ck in ctx_keys {
            let map = self.data.contexts.entry(ck.clone()).or_default();
            *map.entry(name.to_string()).or_insert(0.0) += 1.0;
            *self
                .pending_ctx
                .entry((ck, name.to_string()))
                .or_insert(0.0) += 1.0;
        }

        // Task goal terms (short half-life intent memory).
        if let Some(goal) = args
            .get("goal")
            .and_then(Value::as_str)
            .or_else(|| args.get("task").and_then(Value::as_str))
        {
            for tok in query_tokens(goal) {
                let e = self.data.goal_terms.entry(tok).or_insert((0.0, now_ms));
                let decayed = e.0 * decay_factor(now_ms - e.1, GOAL_HALFLIFE_MS);
                e.0 = decayed + 1.0;
                e.1 = now_ms;
            }
        }

        self.data.recent.push_back(name.to_string());
        while self.data.recent.len() > RECENT_CAP {
            self.data.recent.pop_front();
        }
        self.recent_since_flush.push(name.to_string());
        if self.recent_since_flush.len() > RECENT_CAP {
            self.recent_since_flush.remove(0);
        }

        self.data.updated_ms = now_ms;
        self.dirty = true;
        self.prune_if_oversized(now_ms);
    }

    fn prune_if_oversized(&mut self, now_ms: i64) {
        if self.data.tools.len() > MAX_TOOLS_TRACKED {
            let mut ranked: Vec<(String, f64)> = self
                .data
                .tools
                .keys()
                .map(|k| (k.clone(), self.data.decayed_stat(k, now_ms)))
                .collect();
            ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            let keep: std::collections::HashSet<String> = ranked
                .into_iter()
                .take(MAX_TOOLS_TRACKED)
                .map(|x| x.0)
                .collect();
            self.data.tools.retain(|k, _| keep.contains(k));
        }
        if self.data.contexts.len() > MAX_CONTEXT_KEYS {
            let keys: Vec<String> = self
                .data
                .contexts
                .keys()
                .take(self.data.contexts.len() - MAX_CONTEXT_KEYS)
                .cloned()
                .collect();
            for k in keys {
                self.data.contexts.remove(&k);
            }
        }
        for map in self.data.contexts.values_mut() {
            if map.len() > MAX_CONTEXT_TOOLS {
                let mut items: Vec<(String, f64)> =
                    map.iter().map(|(k, v)| (k.clone(), *v)).collect();
                items.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                let keep: std::collections::HashSet<String> = items
                    .into_iter()
                    .take(MAX_CONTEXT_TOOLS)
                    .map(|x| x.0)
                    .collect();
                map.retain(|k, _| keep.contains(k));
            }
        }
        if self.data.transitions.len() > MAX_TRANSITION_SOURCES {
            let keys: Vec<String> = self
                .data
                .transitions
                .keys()
                .take(self.data.transitions.len() - MAX_TRANSITION_SOURCES)
                .cloned()
                .collect();
            for k in keys {
                self.data.transitions.remove(&k);
            }
        }
        for map in self.data.transitions.values_mut() {
            if map.len() > MAX_TRANSITION_TARGETS {
                let mut items: Vec<(String, f64)> =
                    map.iter().map(|(k, v)| (k.clone(), *v)).collect();
                items.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                let keep: std::collections::HashSet<String> = items
                    .into_iter()
                    .take(MAX_TRANSITION_TARGETS)
                    .map(|x| x.0)
                    .collect();
                map.retain(|k, _| keep.contains(k));
            }
        }
    }

    /// Persist to disk using read-merge-delta-write with atomic replace retries.
    /// Never fails tool execution: returns false on I/O failure and keeps pending deltas.
    pub fn flush_if_due(&mut self, now_ms: i64, force: bool) -> bool {
        if !self.dirty || self.path.is_none() {
            return true;
        }
        if !force && now_ms - self.last_flush_ms < FLUSH_INTERVAL_MS {
            return true;
        }
        self.flush_now()
    }

    pub fn flush_now(&mut self) -> bool {
        let Some(path) = self.path.clone() else {
            return true;
        };
        if !self.dirty {
            return true;
        }
        let now_ms = unix_now_ms();
        for _attempt in 0..3 {
            let mut merged = Self::read_from_disk(&path).unwrap_or_else(|| self.data.clone());
            for (k, delta) in &self.pending_w {
                let entry = merged.tools.entry(k.clone()).or_default();
                let base = eff_weight(entry.weight, entry.last_used_ms, now_ms);
                entry.weight = base + *delta;
                entry.last_used_ms = now_ms;
            }
            for (k, delta) in &self.pending_s {
                let entry = merged.tools.entry(k.clone()).or_default();
                let base = eff_weight(entry.success_weight, entry.last_used_ms, now_ms);
                entry.success_weight = base + *delta;
            }
            for (k, delta) in &self.pending_calls {
                let entry = merged.tools.entry(k.clone()).or_default();
                entry.calls = entry.calls.saturating_add(*delta);
            }
            for ((from, to), delta) in &self.pending_trans {
                let map = merged.transitions.entry(from.clone()).or_default();
                *map.entry(to.clone()).or_insert(0.0) += *delta;
            }
            for ((ck, tool), delta) in &self.pending_ctx {
                let map = merged.contexts.entry(ck.clone()).or_default();
                *map.entry(tool.clone()).or_insert(0.0) += *delta;
            }
            for item in &self.recent_since_flush {
                merged.recent.push_back(item.clone());
            }
            while merged.recent.len() > RECENT_CAP {
                merged.recent.pop_front();
            }
            if self.data.last_app.is_some() {
                merged.last_app = self.data.last_app.clone();
            }
            // Keep goal terms from both.
            for (term, (w, ts)) in &self.data.goal_terms {
                let entry = merged.goal_terms.entry(term.clone()).or_insert((0.0, *ts));
                if *ts >= entry.1 {
                    entry.0 = *w;
                    entry.1 = *ts;
                }
            }
            merged.last_evolve_pool = self.data.last_evolve_pool.clone();
            merged.updated_ms = now_ms;
            merged.version = PROFILE_VERSION;

            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(text) = serde_json::to_string(&merged) {
                let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
                let mut ok = std::fs::write(&tmp, text.as_bytes())
                    .and_then(|_| std::fs::rename(&tmp, &path))
                    .is_ok();
                if !ok {
                    let _ = std::fs::remove_file(&tmp);
                    ok = std::fs::write(&path, text.as_bytes()).is_ok();
                }
                if ok {
                    self.data = merged;
                    self.pending_w.clear();
                    self.pending_s.clear();
                    self.pending_calls.clear();
                    self.pending_trans.clear();
                    self.pending_ctx.clear();
                    self.recent_since_flush.clear();
                    self.dirty = false;
                    self.last_flush_ms = now_ms;
                    return true;
                }
            }
        }
        false
    }

    /// Build the dynamic `super` tools list: 8 base facades + budget-packed top atomic tools.
    pub fn adaptive_tool_defs(&self, budget_chars: usize) -> Vec<Value> {
        let mut out = super_tool_defs();
        let budget = budget_chars.clamp(MIN_SUPER_BUDGET_CHARS, MAX_SUPER_BUDGET_CHARS);
        let mut used = serde_json::to_string(&out).unwrap_or_default().len();
        let now_ms = unix_now_ms();

        let mut ranked = rank_atomic(&self.data, now_ms, None);
        // Slight stability for tools already in last_evolve_pool to reduce churn.
        ranked.sort_by(|a, b| {
            let pa = self.data.last_evolve_pool.contains(&a.0);
            let pb = self.data.last_evolve_pool.contains(&b.0);
            (b.1 + if pb { 0.08 } else { 0.0 })
                .partial_cmp(&(a.1 + if pa { 0.08 } else { 0.0 }))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        let defs = protocol::tool_defs();
        let items = defs.as_array().cloned().unwrap_or_default();
        for (name, _, _) in ranked {
            if SUPER_TOOL_NAMES.contains(&name.as_str()) {
                continue;
            }
            let Some(def) = items
                .iter()
                .find(|d| d["name"].as_str() == Some(name.as_str()))
            else {
                continue;
            };
            let len = serde_json::to_string(def)
                .map(|s| s.len())
                .unwrap_or(usize::MAX);
            if used + len + 2 <= budget {
                used += len + 2;
                out.push(def.clone());
            }
        }
        out
    }

    /// Rank atomic (non-super) tools for current context, optionally boosted by goal text.
    pub fn rank_for_context(
        &self,
        goal: Option<&str>,
        limit: usize,
    ) -> Vec<(String, f64, &'static str)> {
        let now_ms = unix_now_ms();
        let extra_goal = goal.map(|g| {
            let mut m = BTreeMap::new();
            for tok in query_tokens(g) {
                *m.entry(tok).or_insert(0.0) += 1.0;
            }
            m
        });
        let mut ranked = rank_atomic(&self.data, now_ms, extra_goal.as_ref());
        ranked.truncate(limit.clamp(1, 60));
        ranked
    }

    /// IME-like next-tool candidate strip (top K, compact JSON).
    pub fn next_hints(&self, limit: usize) -> Vec<Value> {
        let defs = protocol::tool_defs();
        let items = defs.as_array().cloned().unwrap_or_default();
        let last_name = self.data.recent.back().cloned();
        let limit_n = limit.clamp(1, 8);
        let mut ranked = self.rank_for_context(None, limit_n + 4);
        // Soft anti-echo: swap #1 and #2 when #1 repeats the immediate last call, so
        // slot 0 prefers a fresh next step without dropping the top habit candidate.
        if ranked.len() >= 2 && last_name.as_deref() == Some(ranked[0].0.as_str()) {
            ranked.swap(0, 1);
        }
        let mut out = Vec::new();
        for (name, _score, why) in ranked {
            if out.len() >= limit_n {
                break;
            }
            let Some(def) = items
                .iter()
                .find(|d| d["name"].as_str() == Some(name.as_str()))
            else {
                continue;
            };
            out.push(json!({
                "tool": name,
                "why": why,
                "req": required_params(def),
                "call": "direct or skill.invoke",
            }));
            if out.len() >= limit_n {
                break;
            }
        }
        out
    }

    /// Hybrid retrieval for `skill(discover)`: token relevance + synonyms + personal/context boost.
    pub fn hybrid_discover(&self, query: &str, limit: usize) -> Vec<Value> {
        let q = query.trim().to_ascii_lowercase();
        let tokens = query_tokens(&q);
        let defs = protocol::tool_defs();
        let now_ms = unix_now_ms();
        let mut scored: Vec<(f64, f64, Value)> = Vec::new();

        for item in defs.as_array().cloned().unwrap_or_default() {
            let Some(name) = item["name"].as_str() else {
                continue;
            };
            if SUPER_TOOL_NAMES.contains(&name) {
                continue;
            }
            let desc = item["description"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase();
            let name_l = name.to_ascii_lowercase();
            let ntoks: Vec<String> = ident_tokens(&name_l);
            let d_tokens: Vec<String> = desc
                .split(|c: char| !c.is_alphanumeric())
                .map(str::to_string)
                .filter(|s| s.len() >= 2)
                .collect();

            let mut rel = 0.0;
            let mut matched_tokens = 0usize;
            if q.is_empty() {
                rel = 0.0;
            } else {
                if name_l == q {
                    rel += 120.0;
                } else if name_l.replace('_', " ") == q {
                    rel += 90.0;
                } else if !q.contains(' ') && name_l.starts_with(&q) {
                    rel += 24.0;
                }
                if q.contains(' ') && name_l.replace('_', " ").contains(&q) {
                    rel += 35.0;
                }
                for t in &tokens {
                    let in_name = term_matches(t, &ntoks) || name_l.contains(t.as_str());
                    let in_desc = term_matches(t, &d_tokens) || desc.contains(t.as_str());
                    if in_name {
                        rel += 10.0;
                        matched_tokens += 1;
                    } else if in_desc {
                        rel += 2.5;
                        matched_tokens += 1;
                    }
                }
                if matched_tokens == 0 && !q.is_empty() {
                    continue;
                }
                // Multi-token queries must cover at least half of the meaningful terms
                // (single exact name substring is already admitted above).
                if tokens.len() >= 2 && matched_tokens * 2 < tokens.len() && !name_l.contains(&q) {
                    continue;
                }
                rel += (matched_tokens as f64 / tokens.len().max(1) as f64) * 20.0;
            }

            let (pers, _why) = self.data.score_atomic(name, now_ms, None);
            let pers_capped = pers.min(14.0);
            let total = rel + pers_capped * if q.is_empty() { 1.0 } else { 0.55 };
            let mut hit = item.clone();
            if let Some(map) = hit.as_object_mut() {
                map.insert("score".into(), json!((total * 100.0).round() / 100.0));
                map.insert(
                    "usage_boost".into(),
                    json!((pers_capped * 100.0).round() / 100.0),
                );
            }
            scored.push((total, rel, hit));
        }

        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    a.2["name"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b.2["name"].as_str().unwrap_or(""))
                })
        });
        scored
            .into_iter()
            .take(limit.clamp(1, 60))
            .map(|x| x.2)
            .collect()
    }

    /// Self-evolution pass: compact decayed memory, consolidate vocabularies, compare
    /// direct-exposure pool against the previous baseline and record the new baseline.
    pub fn evolve(&mut self, now_ms: i64) -> Value {
        let prev_pool = self.data.last_evolve_pool.clone();
        let new_pool: Vec<String> = self
            .adaptive_tool_defs(super_budget_chars())
            .into_iter()
            .filter_map(|d| d["name"].as_str().map(str::to_string))
            .filter(|n| !SUPER_TOOL_NAMES.contains(&n.as_str()))
            .collect();

        // Compact all decayed counters into "now" so future decay math stays exact.
        let mut compacted_tools = BTreeMap::new();
        let mut removed = 0usize;
        for (k, s) in &self.data.tools {
            let w = eff_weight(s.weight, s.last_used_ms, now_ms);
            let sw = eff_weight(s.success_weight, s.last_used_ms, now_ms);
            if w < 0.03 {
                removed += 1;
                continue;
            }
            compacted_tools.insert(
                k.clone(),
                ToolStat {
                    weight: w,
                    success_weight: sw,
                    calls: s.calls,
                    last_used_ms: now_ms,
                },
            );
        }
        self.data.tools = compacted_tools;

        for map in self.data.transitions.values_mut() {
            map.retain(|_, w| *w >= 0.05);
            for v in map.values_mut() {
                *v = (*v).min(100.0);
            }
        }
        self.data.transitions.retain(|_, m| !m.is_empty());
        for map in self.data.contexts.values_mut() {
            map.retain(|_, w| *w >= 0.05);
            for v in map.values_mut() {
                *v = (*v).min(100.0);
            }
        }
        self.data.contexts.retain(|_, m| !m.is_empty());
        self.data.goal_terms.retain(|_, v| {
            let (w, ts) = v;
            *w * decay_factor(now_ms - *ts, GOAL_HALFLIFE_MS) >= 0.02
        });
        self.data.last_evolve_pool = new_pool.clone();
        self.data.updated_ms = now_ms;
        self.dirty = true;
        self.flush_now();

        let promoted: Vec<String> = new_pool
            .iter()
            .filter(|t| !prev_pool.contains(t))
            .cloned()
            .collect();
        let demoted: Vec<String> = prev_pool
            .iter()
            .filter(|t| !new_pool.contains(t))
            .cloned()
            .collect();

        let top_habits: Vec<Value> = self
            .rank_for_context(None, 10)
            .into_iter()
            .map(|(n, score, why)| {
                json!({
                    "tool": n, "score": (score * 100.0).round() / 100.0, "reason": why,
                })
            })
            .collect();

        // Tools with high recent failure ratio (>=35% weighted failures with >=2 effective uses).
        let mut risky: Vec<Value> = Vec::new();
        for (name, s) in &self.data.tools {
            if s.weight >= 2.0 {
                let fail_ratio = 1.0 - (s.success_weight / s.weight).clamp(0.0, 1.0);
                if fail_ratio >= 0.35 {
                    risky.push(json!({
                        "tool": name,
                        "fail_ratio": (fail_ratio * 100.0).round() / 100.0,
                        "effective_uses": (s.weight * 100.0).round() / 100.0,
                    }));
                }
            }
        }

        json!({
            "ok": true,
            "action": "evolve",
            "direct_pool_count": new_pool.len(),
            "direct_pool": new_pool,
            "promoted_since_last_evolve": promoted,
            "demoted_since_last_evolve": demoted,
            "top_habits": top_habits,
            "learned_contexts": self.data.contexts.len(),
            "learned_transition_sources": self.data.transitions.len(),
            "pruned_stale_tools": removed,
            "risky_failure_prone_tools": risky,
            "hint": "Usage profile self-consolidated and persisted. Personal habits continuously shape --tools super tools/list and _next_tools.",
        })
    }
}

fn rank_atomic(
    data: &PersistedProfile,
    now_ms: i64,
    extra_goal: Option<&BTreeMap<String, f64>>,
) -> Vec<(String, f64, &'static str)> {
    let defs = protocol::tool_defs();
    let mut out = Vec::new();
    for item in defs.as_array().cloned().unwrap_or_default() {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        if SUPER_TOOL_NAMES.contains(&name) {
            continue;
        }
        let (score, why) = data.score_atomic(name, now_ms, extra_goal);
        out.push((name.to_string(), score, why));
    }
    out.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// Attach compact `_next_tools` to a top-level tool result (used for `ToolProfile::Super`).
/// JSON-object payloads get `_next_tools` as a top key; plain-text payloads get a short suffix.
pub fn attach_next_tools(mut res: Value) -> Value {
    let hints = {
        let guard = global().lock().unwrap_or_else(|e| e.into_inner());
        guard.next_hints(4)
    };
    if hints.is_empty() {
        return res;
    }
    let Some(first) = res
        .get_mut("content")
        .and_then(Value::as_array_mut)
        .and_then(|arr| arr.first_mut())
    else {
        return res;
    };
    let Some(raw_text) = first
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return res;
    };
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw_text) {
        let mut new_map = serde_json::Map::new();
        new_map.insert("_next_tools".into(), Value::Array(hints));
        for (k, v) in map {
            new_map.insert(k, v);
        }
        first["text"] = json!(Value::Object(new_map).to_string());
    } else {
        let summary: Vec<String> = hints
            .iter()
            .filter_map(|h| {
                h["tool"]
                    .as_str()
                    .map(|n| format!("{n}({})", h["why"].as_str().unwrap_or("fit")))
            })
            .collect();
        first["text"] = json!(format!("{raw_text}\n[_next_tools] {}", summary.join(", ")));
    }
    res
}

fn global() -> &'static Mutex<AdaptiveEngine> {
    static GLOBAL: OnceLock<Mutex<AdaptiveEngine>> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        let engine = default_usage_path()
            .map(AdaptiveEngine::with_path)
            .unwrap_or_else(AdaptiveEngine::in_memory);
        Mutex::new(engine)
    })
}

pub fn record_tool_use(name: &str, args: &Value, is_error: bool) {
    if !adaptive_enabled() {
        return;
    }
    let now = unix_now_ms();
    let mut guard = global().lock().unwrap_or_else(|e| e.into_inner());
    guard.record(name, args, is_error, now);
    let _ = guard.flush_if_due(now, false);
}

pub fn adaptive_super_tool_defs() -> Vec<Value> {
    if !adaptive_enabled() {
        return super_tool_defs();
    }
    let budget = super_budget_chars();
    let guard = global().lock().unwrap_or_else(|e| e.into_inner());
    guard.adaptive_tool_defs(budget)
}

pub fn recommend_tools(goal: Option<&str>, limit: usize) -> Value {
    let guard = global().lock().unwrap_or_else(|e| e.into_inner());
    let items = protocol::tool_defs()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let ranked = guard.rank_for_context(goal, limit.clamp(1, 20));
    let mut tools = Vec::new();
    for (name, score, why) in ranked {
        if let Some(def) = items
            .iter()
            .find(|d| d["name"].as_str() == Some(name.as_str()))
        {
            tools.push(json!({
                "name": name,
                "score": (score * 100.0).round() / 100.0,
                "reason": why,
                "required": required_params(def),
                "inputSchema": def["inputSchema"],
            }));
        }
    }
    json!({
        "ok": true,
        "action": "recommend",
        "goal": goal.unwrap_or(""),
        "count": tools.len(),
        "tools": tools,
        "hint": "Call by exact name directly (if in tools/list or on updated bridges) or skill(action=\"invoke\", tool=\"<name>\", args={...}).",
    })
}

pub fn hybrid_discover(query: &str, limit: usize) -> Vec<Value> {
    if !adaptive_enabled() {
        // Legacy literal substring search when adaptive mode is explicitly disabled.
        let q = query.trim().to_ascii_lowercase();
        let defs = protocol::tool_defs();
        let mut hits = Vec::new();
        for item in defs.as_array().cloned().unwrap_or_default() {
            let Some(name) = item["name"].as_str() else {
                continue;
            };
            if SUPER_TOOL_NAMES.contains(&name) {
                continue;
            }
            let desc = item["description"].as_str().unwrap_or("");
            let hit = if q.is_empty() {
                Some(json!({"name": name, "description": desc}))
            } else if name.to_ascii_lowercase().contains(&q)
                || desc.to_ascii_lowercase().contains(&q)
            {
                Some(json!({"name": name, "description": desc, "inputSchema": item["inputSchema"]}))
            } else {
                None
            };
            if let Some(h) = hit {
                hits.push(h);
                if hits.len() >= limit {
                    break;
                }
            }
        }
        return hits;
    }
    let guard = global().lock().unwrap_or_else(|e| e.into_inner());
    guard.hybrid_discover(query, limit)
}

pub fn evolve_now() -> Value {
    let mut guard = global().lock().unwrap_or_else(|e| e.into_inner());
    guard.evolve(unix_now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_popular(engine: &mut AdaptiveEngine, tool: &str, times: usize, now_ms: i64) {
        for i in 0..times {
            engine.record(tool, &json!({}), false, now_ms - (times - i) as i64 * 1000);
        }
    }

    #[test]
    fn long_term_frequency_decays_so_recent_tools_overtake_old_burned_in_words() {
        let mut e = AdaptiveEngine::in_memory();
        let now = 100_000_000_000i64;
        // Tool used 60 times 20 days ago (7 half-lives -> heavily decayed).
        for i in 0..60 {
            e.record(
                "replay_run",
                &json!({}),
                false,
                now - 20 * 24 * 3_600_000 - i * 10_000,
            );
        }
        // Tool used 6 times just now.
        seed_popular(&mut e, "find_control", 6, now);
        let ranked = e.rank_for_context(None, 30);
        let pos_recent = ranked
            .iter()
            .position(|(n, _, _)| n == "find_control")
            .unwrap();
        let pos_old = ranked
            .iter()
            .position(|(n, _, _)| n == "replay_run")
            .unwrap();
        assert!(
            pos_recent < pos_old,
            "recent habit should beat stale high count: {pos_recent} vs {pos_old}"
        );
    }

    #[test]
    fn schema_budget_not_tool_count_decides_extra_pool_size() {
        let e = AdaptiveEngine::in_memory();
        let base = serde_json::to_string(&super_tool_defs()).unwrap();
        assert!(
            base.len() <= 9_000,
            "base facade schema drifted: {}",
            base.len()
        );

        let small = e.adaptive_tool_defs(11_000);
        let large = e.adaptive_tool_defs(36_000);
        for list in [&small, &large] {
            let arr = serde_json::to_string(list).unwrap().len();
            assert!(
                arr <= if std::ptr::eq(list, &small) {
                    11_000
                } else {
                    36_000
                }
            );
            assert!(list.len() >= 8);
            let names: Vec<&str> = list.iter().filter_map(|d| d["name"].as_str()).collect();
            assert_eq!(&names[..8], SUPER_TOOL_NAMES);
            let mut uniq = std::collections::HashSet::new();
            for n in &names {
                assert!(uniq.insert(*n), "duplicate tool {n}");
            }
        }
        assert!(
            large.len() > small.len(),
            "larger budget should admit more tools"
        );
    }

    #[test]
    fn transitions_context_and_app_affinity_boost_next_step_candidates() {
        let mut e = AdaptiveEngine::in_memory();
        let now = unix_now_ms();
        // Repeated workflow: window_state -> set_element_value in app "eplan".
        for _ in 0..10 {
            e.record(
                "window_state",
                &json!({"window": "EPLAN Electric P8"}),
                false,
                now,
            );
            e.record(
                "set_element_value",
                &json!({"window": "EPLAN Electric P8"}),
                false,
                now + 100,
            );
        }
        let hints = e.next_hints(6);
        let names: Vec<&str> = hints.iter().filter_map(|h| h["tool"].as_str()).collect();
        assert!(
            names.contains(&"set_element_value"),
            "expected collocation boost in hints: {names:?}"
        );
    }

    #[test]
    fn goal_intent_boosts_relevant_tools() {
        let e = AdaptiveEngine::in_memory();
        let ranked = e.rank_for_context(Some("browser navigate url extract tables"), 8);
        assert!(
            ranked
                .iter()
                .take(4)
                .any(|(n, _, _)| n.starts_with("browser_") || n == "browser_extract"),
            "goal boost failed: {ranked:?}"
        );
    }

    #[test]
    fn hybrid_discover_handles_multi_token_and_chinese_queries() {
        let e = AdaptiveEngine::in_memory();
        let multi = e.hybrid_discover("element value", 5);
        assert!(
            multi.iter().any(|t| t["name"] == "set_element_value"),
            "multi token failed: {multi:?}"
        );
        let cn = e.hybrid_discover("截图", 6);
        assert!(
            cn.iter()
                .any(|t| t["name"] == "capture_screen" || t["name"] == "capture_window"),
            "chinese synonym failed: {cn:?}"
        );
        let inv = e.hybrid_discover("pointer_control", 3);
        assert_eq!(inv[0]["name"], "pointer_control");
        assert!(inv[0]["inputSchema"].is_object());
    }

    #[test]
    fn persistence_merges_concurrent_process_deltas_and_survives_corrupt_file() {
        let dir = std::env::temp_dir().join(format!(
            "cua-tool-adapt-test-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tool_usage_profile.json");

        let mut a = AdaptiveEngine::with_path(path.clone());
        let mut b = AdaptiveEngine::with_path(path.clone());
        let now = unix_now_ms();
        seed_popular(&mut a, "window_input", 4, now);
        assert!(a.flush_now());
        seed_popular(&mut b, "click", 3, now);
        // b flushes after a: read-merge must keep a's window_input counts AND b's click counts.
        assert!(b.flush_now());

        let reloaded = AdaptiveEngine::with_path(path.clone());
        let wa = reloaded.data.decayed_stat("window_input", now + 10_000);
        let wb = reloaded.data.decayed_stat("click", now + 10_000);
        assert!(wa >= 3.5, "window_input merged weight lost: {wa}");
        assert!(wb >= 2.5, "click merged weight lost: {wb}");

        // Corrupt file on disk: never panics, keeps fresh default store.
        std::fs::write(&path, b"{not valid json").unwrap();
        let corrupt = AdaptiveEngine::with_path(path.clone());
        assert_eq!(corrupt.data.tools.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evolve_compacts_and_reports_promotions() {
        let mut e = AdaptiveEngine::in_memory();
        let now = unix_now_ms();
        seed_popular(&mut e, "window_input", 12, now);
        seed_popular(&mut e, "accessibility_tree", 10, now);
        let report = e.evolve(now + 1_000);
        assert_eq!(report["ok"], true);
        let pool: Vec<&str> = report["direct_pool"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            pool.contains(&"window_input"),
            "learned frequent tool should enter direct pool: {pool:?}"
        );
    }

    #[test]
    fn attach_suggestions_preserves_json_payload_and_adds_prefix_field() {
        let res = attach_next_tools(protocol::tool_ok(json!({"ok": true, "value": 42})));
        assert_eq!(res["isError"], false);
        let text = res["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["value"], 42);
        assert!(parsed["_next_tools"].is_array());
        assert!(parsed["_next_tools"].as_array().unwrap().len() <= 4);

        // Non-JSON plain text stays plain text with appended hint line.
        let plain = attach_next_tools(
            json!({"content": [{"type": "text", "text": "plain ok"}], "isError": false}),
        );
        let ptxt = plain["content"][0]["text"].as_str().unwrap();
        assert!(ptxt.starts_with("plain ok"));
        assert!(ptxt.contains("_next_tools"));
    }

    #[test]
    fn facade_calls_do_not_pollute_atomic_bigrams() {
        let mut e = AdaptiveEngine::in_memory();
        let base = 1_800_000_000_000;
        e.record("window_state", &json!({}), false, base);
        e.record("skill", &json!({"action":"invoke"}), false, base + 10);
        e.record("click", &json!({}), false, base + 20);
        assert_eq!(
            e.data.recent,
            vec!["window_state".to_string(), "click".to_string()]
        );
        assert_eq!(e.data.transitions["window_state"]["click"], 1.0);
        assert!(!e.data.tools.contains_key("skill"));
    }
}
