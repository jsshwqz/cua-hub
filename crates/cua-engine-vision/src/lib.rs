//! Vision-language-model engines: Anthropic Computer Use (`computer_20260801` /
//! `computer_20250124`), OpenAI Chat Completions & Responses API native `computer`,
//! and Google Gemini GA `computer_use`.

pub mod gemini;
pub mod openai;

pub use gemini::{GeminiConfig, GeminiEnvironment, GeminiVisionEngine};
pub use openai::{
    parse_action, parse_responses_computer_output, OpenAiApiMode, OpenAiConfig, OpenAiVisionEngine,
};

use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use cua_core::{
    Action, Engine, EngineKind, EngineTokenUsage, Error, MouseButton, Observation, Point, Result,
    StepRecord,
};
use serde_json::{json, Value};

const API_VERSION: &str = "2023-06-01";
const COMPUTER_BETA_20250124: &str = "computer-use-2025-01-24";
const COMPUTER_BETA_20260801: &str = "computer-use-2026-08-01";

/// Anthropic Computer Use protocol generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnthropicComputerProtocol {
    /// Latest toolset (`computer_20260801`, `enable_zoom: true`, halt-on-first-error batching).
    #[default]
    V20260801,
    /// Legacy protocol (`computer_20250124`) for older models or gateways.
    V20250124,
}

impl AnthropicComputerProtocol {
    pub fn from_env() -> Self {
        match std::env::var("CUA_HUB_ANTHROPIC_COMPUTER_BETA")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "computer-use-2025-01-24" | "20250124" | "legacy" => Self::V20250124,
            _ => Self::V20260801,
        }
    }

    pub fn beta_header(self) -> &'static str {
        match self {
            Self::V20260801 => COMPUTER_BETA_20260801,
            Self::V20250124 => COMPUTER_BETA_20250124,
        }
    }

    pub fn tool_type(self) -> &'static str {
        match self {
            Self::V20260801 => "computer_20260801",
            Self::V20250124 => "computer_20250124",
        }
    }
}

/// Context management policy across multi-step vision loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContextStrategy {
    /// Keep history intact and mark ephemeral prompt-cache breakpoints.
    #[default]
    PromptCache,
    /// Once user turns reach `trigger_turns`, prune old screenshot images to
    /// preserve only the most recent `keep_recent` screenshots.
    BatchPrune {
        trigger_turns: usize,
        keep_recent: usize,
    },
}

impl ContextStrategy {
    /// Read `CUA_HUB_CONTEXT_STRATEGY` (`prompt_cache` or `batch_prune`), defaulting to `PromptCache`.
    pub fn from_env() -> Self {
        match std::env::var("CUA_HUB_CONTEXT_STRATEGY")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "batch_prune" | "prune" => Self::BatchPrune {
                trigger_turns: 20,
                keep_recent: 2,
            },
            _ => Self::PromptCache,
        }
    }
}

/// Configuration for the Anthropic provider.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: u32,
}

impl AnthropicConfig {
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("ANTHROPIC_API_KEY")
            .map_err(|_| Error::Config("ANTHROPIC_API_KEY is not set".into()))?;
        Ok(Self {
            api_key,
            base_url: std::env::var("ANTHROPIC_BASE_URL")
                .unwrap_or_else(|_| "https://api.anthropic.com".into()),
            model: std::env::var("CUA_HUB_MODEL").unwrap_or_else(|_| "claude-sonnet-4-6".into()),
            max_tokens: 2048,
        })
    }
}

/// Wraps the vision engine into the generic [`Engine`] trait.
pub struct VisionEngine {
    provider: AnthropicProvider,
}

impl VisionEngine {
    pub fn new(config: AnthropicConfig) -> Self {
        Self {
            provider: AnthropicProvider::new(config),
        }
    }
}

#[async_trait]
impl Engine for VisionEngine {
    fn name(&self) -> &'static str {
        "anthropic-computer-use"
    }

    fn kind(&self) -> EngineKind {
        EngineKind::Vision
    }

    async fn next_action(
        &mut self,
        task: &str,
        observation: &Observation,
        _history: &[StepRecord],
    ) -> Result<Action> {
        self.provider.next(task, observation).await
    }

    async fn on_action_result(&mut self, record: &StepRecord) {
        self.provider.note_result(record);
    }

    fn token_usage(&self) -> Option<EngineTokenUsage> {
        Some(self.provider.token_usage())
    }
}

/// What an assistant turn asks of us.
enum Turn {
    /// Run this action and answer its tool use with the next observation.
    Act(Action),
    /// The turn produced nothing runnable but did produce tool uses we rejected;
    /// their error results go out next step.
    Acknowledge,
    /// Text only: completion markers, or nothing usable.
    Report { texts: Vec<String> },
}

/// Stateful Anthropic Messages API client implementing the computer tool loop.
pub struct AnthropicProvider {
    http: reqwest::Client,
    config: AnthropicConfig,
    messages: Vec<Value>,
    display: (u32, u32),
    /// Tool uses awaiting a result, as (tool_use_id, parsed action).
    pending: VecDeque<(String, Action)>,
    /// Extra tool_use ids from the same turn that we intentionally skip.
    skipped: Vec<String>,
    /// Tool uses we cannot execute, as (tool_use_id, why). They still owe the
    /// API a `tool_result`, so they are queued as error results rather than dropped.
    failed: Vec<(String, String)>,
    /// Result note for the tool use we just executed.
    pending_note: Option<String>,
    started: bool,
    protocol: AnthropicComputerProtocol,
    context_strategy: ContextStrategy,
    usage: EngineTokenUsage,
}

impl AnthropicProvider {
    pub fn new(config: AnthropicConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self {
            http,
            config,
            messages: Vec::new(),
            display: (0, 0),
            pending: VecDeque::new(),
            skipped: Vec::new(),
            failed: Vec::new(),
            pending_note: None,
            started: false,
            protocol: AnthropicComputerProtocol::from_env(),
            context_strategy: ContextStrategy::from_env(),
            usage: EngineTokenUsage::default(),
        }
    }

    pub fn with_protocol(mut self, protocol: AnthropicComputerProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    pub fn with_context_strategy(mut self, strategy: ContextStrategy) -> Self {
        self.context_strategy = strategy;
        self
    }

    pub fn token_usage(&self) -> EngineTokenUsage {
        self.usage
    }

    /// Record the outcome of the last executed action for the next tool_result.
    pub fn note_result(&mut self, record: &StepRecord) {
        if let Some(note) = &record.note {
            self.pending_note = Some(note.clone());
        }
    }

    fn prepare_user_message(&mut self, obs: &Observation) {
        if let Some(blocks) = self.take_ack(obs) {
            self.messages
                .push(json!({ "role": "user", "content": blocks }));
        } else if matches!(
            self.messages.last().and_then(|m| m["role"].as_str()),
            Some("assistant")
        ) {
            let mut content = vec![
                json!({ "type": "text", "text": "Continue with the task. Current screen attached." }),
            ];
            append_observation_blocks(&mut content, obs);
            self.messages
                .push(json!({ "role": "user", "content": content }));
        }
        if let ContextStrategy::BatchPrune {
            trigger_turns,
            keep_recent,
        } = self.context_strategy
        {
            if self.messages.len() >= trigger_turns {
                prune_old_screenshot_blocks(&mut self.messages, keep_recent);
            }
        }
    }

    pub async fn next(&mut self, task: &str, obs: &Observation) -> Result<Action> {
        if !self.started {
            self.display = (obs.width, obs.height);
            let mut content = vec![json!({ "type": "text", "text": format!("TASK: {task}") })];
            append_observation_blocks(&mut content, obs);
            self.messages
                .push(json!({ "role": "user", "content": content }));
            self.started = true;
        } else {
            self.prepare_user_message(obs);
        }

        let body = self.request_body();
        let response = self.send_with_retry(&body).await?;
        self.usage.add(EngineTokenUsage::from_usage_json(&response));

        let content = response["content"]
            .as_array()
            .ok_or_else(|| Error::Provider("missing content array".into()))?
            .clone();

        self.messages
            .push(json!({ "role": "assistant", "content": content.clone() }));

        match self.record_assistant_turn(&content) {
            Turn::Act(action) => Ok(action),
            Turn::Acknowledge => {
                tracing::warn!(
                    "no executable tool call this turn; answering the rejected ones next step"
                );
                Ok(Action::Wait { ms: 200 })
            }
            Turn::Report { texts } => {
                let joined = texts.join("\n");
                if let Some(rest) = joined.split("TASK_COMPLETE").nth(1) {
                    let summary = rest.trim_start_matches([':', ' ']).trim().to_string();
                    return Ok(Action::Done {
                        summary: if summary.is_empty() {
                            "task complete".into()
                        } else {
                            summary
                        },
                    });
                }
                if let Some(rest) = joined.split("TASK_FAILED").nth(1) {
                    let reason = rest.trim_start_matches([':', ' ']).trim().to_string();
                    return Ok(Action::Fail {
                        reason: if reason.is_empty() {
                            "model reported failure".into()
                        } else {
                            reason
                        },
                    });
                }
                tracing::warn!("model returned no tool call; nudging");
                Ok(Action::Wait { ms: 500 })
            }
        }
    }

    /// Sort one assistant turn's tool uses into what can run, what must be
    /// acknowledged without running, and what cannot be executed at all.
    ///
    /// The third bucket is the one that used to be dropped with a warning. The
    /// assistant message carrying it is already in history, and the API rejects
    /// any request where a `tool_use` has no matching `tool_result` — a 400 that
    /// is not retryable, so one unsupported action (the computer tool's
    /// `left_mouse_down`, for instance) poisoned every later step of the task.
    fn record_assistant_turn(&mut self, content: &[Value]) -> Turn {
        let mut executable: std::collections::VecDeque<(String, Action)> = Default::default();
        let mut texts = Vec::new();
        for block in content {
            match block["type"].as_str() {
                Some("tool_use") => {
                    let id = block["id"].as_str().unwrap_or_default().to_string();
                    match parse_tool_input(&block["input"]) {
                        Ok(action) => executable.push_back((id, action)),
                        Err(e) => {
                            tracing::warn!(
                                tool_use_id = %id,
                                error = %e,
                                "unsupported tool call; answering it with an error result"
                            );
                            self.failed
                                .push((id, format!("cua-hub cannot execute this action: {e}")));
                        }
                    }
                }
                Some("text") => {
                    if let Some(t) = block["text"].as_str() {
                        texts.push(t.to_string());
                    }
                }
                _ => {}
            }
        }

        if let Some((id, action)) = executable.pop_front() {
            // The rest of the turn is acknowledged but not executed: one action
            // per step keeps the screenshot that answers it honest.
            self.skipped
                .extend(executable.into_iter().map(|(id, _)| id));
            self.pending.push_back((id, action.clone()));
            return Turn::Act(action);
        }
        if !self.failed.is_empty() {
            // Rejected calls outrank a `TASK_COMPLETE` in the same turn: the
            // history still has to be made valid before anything else can work.
            return Turn::Acknowledge;
        }
        Turn::Report { texts }
    }

    /// The user message that answers the previous turn, or `None` when nothing
    /// is owed. Every pending, skipped and failed tool use contributes exactly
    /// one `tool_result`; the current screenshot rides along on one of them so
    /// the model can see what its rejected action did not do.
    fn take_ack(&mut self, obs: &Observation) -> Option<Vec<Value>> {
        let executed = self.pending.pop_front();
        let skipped = std::mem::take(&mut self.skipped);
        let failed = std::mem::take(&mut self.failed);
        if executed.is_none() && skipped.is_empty() && failed.is_empty() {
            return None;
        }

        let mut blocks = Vec::new();
        let mut attach_screen = true;
        if let Some((tool_use_id, _)) = executed {
            let note = self.pending_note.take().unwrap_or_else(|| "done".into());
            let mut content = vec![json!({ "type": "text", "text": note })];
            if attach_screen {
                append_observation_blocks(&mut content, obs);
                attach_screen = false;
            }
            blocks.push(json!({
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": content
            }));
        }
        let had_failure = !failed.is_empty();
        for id in skipped {
            let reason = if had_failure {
                "Not executed: an earlier action in this turn failed."
            } else {
                "skipped: only one action per step is executed"
            };
            blocks.push(json!({
                "type": "tool_result",
                "tool_use_id": id,
                "content": reason
            }));
        }
        for (id, reason) in failed {
            let mut content = vec![json!({ "type": "text", "text": reason })];
            if attach_screen {
                append_observation_blocks(&mut content, obs);
                attach_screen = false;
            }
            blocks.push(json!({
                "type": "tool_result",
                "tool_use_id": id,
                "content": content,
                "is_error": true
            }));
        }
        Some(blocks)
    }

    /// Tool uses in history that still owe a result. Used by tests to assert the
    /// chain stays valid; a non-empty answer here means the next request 400s.
    #[cfg(test)]
    fn unmatched_tool_uses(&self) -> Vec<String> {
        let mut owed: Vec<String> = Vec::new();
        for message in &self.messages {
            let Some(blocks) = message["content"].as_array() else {
                continue;
            };
            for block in blocks {
                match block["type"].as_str() {
                    Some("tool_use") => {
                        if let Some(id) = block["id"].as_str() {
                            owed.push(id.to_string());
                        }
                    }
                    Some("tool_result") => {
                        if let Some(id) = block["tool_use_id"].as_str() {
                            owed.retain(|owed| owed != id);
                        }
                    }
                    _ => {}
                }
            }
        }
        owed
    }

    fn request_body(&self) -> Value {
        let mut system = json!([{
            "type": "text",
            "text": system_prompt(self.display.0, self.display.1)
        }]);
        let mut messages = self.messages.clone();
        if self.context_strategy == ContextStrategy::PromptCache {
            if let Some(sys_last) = system.as_array_mut().and_then(|a| a.last_mut()) {
                sys_last["cache_control"] = json!({ "type": "ephemeral" });
            }
            if let Some(last_msg) = messages.last_mut() {
                if let Some(last_block) = last_msg["content"]
                    .as_array_mut()
                    .and_then(|a| a.last_mut())
                {
                    last_block["cache_control"] = json!({ "type": "ephemeral" });
                }
            }
        }
        let mut tool = json!({
            "type": self.protocol.tool_type(),
            "name": "computer",
            "display_width_px": self.display.0,
            "display_height_px": self.display.1,
            "display_number": 1
        });
        if self.protocol == AnthropicComputerProtocol::V20260801 {
            tool["enable_zoom"] = json!(true);
        }
        json!({
            "model": self.config.model,
            "max_tokens": self.config.max_tokens,
            "system": system,
            "tools": [tool],
            "messages": messages
        })
    }

    async fn send_with_retry(&mut self, body: &Value) -> Result<Value> {
        let url = format!("{}/v1/messages", self.config.base_url.trim_end_matches('/'));
        let mut last_err = None;
        for attempt in 0..3u32 {
            let result = self
                .http
                .post(&url)
                .header("x-api-key", &self.config.api_key)
                .header("anthropic-version", API_VERSION)
                .header("anthropic-beta", self.protocol.beta_header())
                .json(body)
                .send()
                .await;

            match result {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    if status.is_success() {
                        let value: Value = serde_json::from_str(&text).map_err(|e| {
                            Error::Provider(format!("invalid JSON response: {e}; body={text}"))
                        })?;
                        if value["type"] == "error" {
                            let msg = value["error"]["message"]
                                .as_str()
                                .unwrap_or("unknown API error")
                                .to_string();
                            return Err(Error::Provider(msg));
                        }
                        return Ok(value);
                    }

                    let retryable = status.as_u16() == 429 || status.is_server_error();
                    let msg = format!(
                        "HTTP {}: {}",
                        status,
                        text.chars().take(600).collect::<String>()
                    );
                    if !retryable || attempt == 2 {
                        return Err(Error::Provider(msg));
                    }
                    last_err = Some(msg);
                }
                Err(e) => {
                    if attempt == 2 {
                        return Err(Error::Provider(e.to_string()));
                    }
                    last_err = Some(e.to_string());
                }
            }
            let backoff = Duration::from_millis(800 * 2u64.pow(attempt));
            tracing::warn!(attempt, error = ?last_err, "retrying provider call");
            tokio::time::sleep(backoff).await;
        }
        Err(Error::Provider(
            last_err.unwrap_or_else(|| "provider call failed".into()),
        ))
    }
}

fn append_observation_blocks(content: &mut Vec<Value>, obs: &Observation) {
    if let Some(block) = tree_block(obs) {
        content.push(block);
    }
    if let Some(block) = elements_block(obs) {
        content.push(block);
    }
    content.push(image_block(obs));
}

/// Replace older `"type": "image"` blocks across `messages`, retaining the most
/// recent `keep_recent` screenshots to bound multi-turn context size.
pub fn prune_old_screenshot_blocks(messages: &mut [Value], keep_recent: usize) {
    let mut image_positions: Vec<(usize, usize)> = Vec::new();
    for (mi, msg) in messages.iter().enumerate() {
        if let Some(blocks) = msg["content"].as_array() {
            for (bi, block) in blocks.iter().enumerate() {
                if block["type"].as_str() == Some("image") {
                    image_positions.push((mi, bi));
                } else if let Some(inner) = block["content"].as_array() {
                    if inner.iter().any(|ib| ib["type"].as_str() == Some("image")) {
                        image_positions.push((mi, bi));
                    }
                }
            }
        }
    }
    let to_prune = image_positions.len().saturating_sub(keep_recent);
    for (mi, bi) in image_positions.into_iter().take(to_prune) {
        if let Some(blocks) = messages[mi]["content"].as_array_mut() {
            if blocks[bi]["type"].as_str() == Some("image") {
                blocks[bi] = json!({ "type": "text", "text": "[earlier screenshot pruned]" });
            } else if let Some(inner) = blocks[bi]["content"].as_array_mut() {
                for ib in inner.iter_mut() {
                    if ib["type"].as_str() == Some("image") {
                        *ib = json!({ "type": "text", "text": "[earlier screenshot pruned]" });
                    }
                }
            }
        }
    }
}

fn tree_block(obs: &Observation) -> Option<Value> {
    obs.ui_tree
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            json!({
                "type": "text",
                "text": format!("Accessibility tree (partial, indentation = depth):\n{t}")
            })
        })
}

fn elements_block(obs: &Observation) -> Option<Value> {
    obs.ui_elements
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            json!({
                "type": "text",
                "text": format!(
                    "Element registry (reading order; the numbers are for reading only — act via window_state element_index or targets, not these):\n{t}"
                )
            })
        })
}

fn image_block(obs: &Observation) -> Value {
    json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": obs.media_type.clone(),
            "data": obs.base64()
        }
    })
}

fn system_prompt(width: u32, height: u32) -> String {
    format!(
        "You are a computer-use agent controlling a {width}x{height} desktop through mouse and keyboard.\n\
         Rules:\n\
         - Use the computer tool for every interaction. Coordinates are in the {width}x{height} screenshot space.\n\
         - Prefer keyboard shortcuts over clicking when reliable (e.g. ctrl+l to focus a browser address bar).\n\
         - After each action you receive a fresh screenshot. Verify the result before continuing.\n\
         - Keep actions minimal; do not repeat a failed action more than twice; try a different approach instead.\n\
         - Never run destructive commands (deleting files, formatting disks, shutting down) unless the task explicitly asks.\n\
         - When the task is complete, do not call tools; reply exactly `TASK_COMPLETE: <one-line summary>`.\n\
         - If the task is impossible, reply exactly `TASK_FAILED: <reason>`."
    )
}

fn parse_tool_input(input: &Value) -> Result<Action> {
    let action = input["action"]
        .as_str()
        .ok_or_else(|| Error::InvalidAction("tool input has no action".into()))?;

    let coord = |key: &str| -> Option<Point> {
        input[key]
            .as_array()
            .and_then(|a| match (a.first()?.as_i64(), a.get(1)?.as_i64()) {
                (Some(x), Some(y)) => {
                    Some(Point::new(i32::try_from(x).ok()?, i32::try_from(y).ok()?))
                }
                _ => None,
            })
    };

    Ok(match action {
        "screenshot" => Action::Wait { ms: 300 },
        "wait" => {
            let secs = input["duration"].as_f64().unwrap_or(1.0);
            let ms = if secs.is_finite() && secs >= 0.0 {
                (secs * 1000.0).min(60_000.0) as u64
            } else {
                0
            };
            Action::Wait { ms }
        }
        "mouse_move" => Action::Move {
            to: coord("coordinate")
                .ok_or_else(|| Error::InvalidAction("mouse_move without coordinate".into()))?,
        },
        "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" => {
            let button = match action {
                "right_click" => MouseButton::Right,
                "middle_click" => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            Action::Click {
                at: coord("coordinate")
                    .ok_or_else(|| Error::InvalidAction(format!("{action} without coordinate")))?,
                button,
                double: matches!(action, "double_click" | "triple_click"),
            }
        }
        "left_click_drag" => Action::Drag {
            from: coord("start_coordinate")
                .ok_or_else(|| Error::InvalidAction("drag without start_coordinate".into()))?,
            to: coord("coordinate")
                .ok_or_else(|| Error::InvalidAction("drag without coordinate".into()))?,
        },
        "type" => Action::Type {
            text: input["text"].as_str().unwrap_or_default().to_string(),
            interval_ms: 8,
        },
        "key" => Action::Key {
            combo: input["text"].as_str().unwrap_or_default().to_string(),
        },
        "hold_key" => Action::Key {
            combo: input["text"].as_str().unwrap_or_default().to_string(),
        },
        "scroll" => {
            let dir = input["scroll_direction"].as_str().unwrap_or("down");
            let raw_amount = input["scroll_amount"].as_i64().unwrap_or(3);
            let amount = i32::try_from(raw_amount)
                .map_err(|_| Error::InvalidAction("scroll_amount out of range".into()))?;
            let (dx, dy) = match dir {
                "up" => (0, amount.saturating_neg()),
                "down" => (0, amount),
                "left" => (amount.saturating_neg(), 0),
                "right" => (amount, 0),
                _ => (0, amount),
            };
            let at = coord("coordinate").unwrap_or(Point::new(0, 0));
            Action::Scroll {
                at,
                dx: dx.saturating_mul(3),
                dy: dy.saturating_mul(3),
            }
        }
        "zoom" => {
            let region = input["region"].as_array().ok_or_else(|| {
                Error::InvalidAction("zoom requires `region: [x1, y1, x2, y2]`".into())
            })?;
            if region.len() != 4 {
                return Err(Error::InvalidAction(
                    "zoom `region` must contain exactly 4 coordinates [x1, y1, x2, y2]".into(),
                ));
            }
            let x1 =
                i32::try_from(region[0].as_i64().ok_or_else(|| {
                    Error::InvalidAction("zoom region[0] must be integer".into())
                })?)
                .map_err(|_| Error::InvalidAction("zoom x1 out of range".into()))?;
            let y1 =
                i32::try_from(region[1].as_i64().ok_or_else(|| {
                    Error::InvalidAction("zoom region[1] must be integer".into())
                })?)
                .map_err(|_| Error::InvalidAction("zoom y1 out of range".into()))?;
            let x2 =
                i32::try_from(region[2].as_i64().ok_or_else(|| {
                    Error::InvalidAction("zoom region[2] must be integer".into())
                })?)
                .map_err(|_| Error::InvalidAction("zoom x2 out of range".into()))?;
            let y2 =
                i32::try_from(region[3].as_i64().ok_or_else(|| {
                    Error::InvalidAction("zoom region[3] must be integer".into())
                })?)
                .map_err(|_| Error::InvalidAction("zoom y2 out of range".into()))?;
            if x2 <= x1 || y2 <= y1 {
                return Err(Error::InvalidAction(format!(
                    "zoom region [{x1},{y1},{x2},{y2}] must have x2 > x1 and y2 > y1"
                )));
            }
            Action::Zoom {
                x: x1,
                y: y1,
                width: (x2 - x1) as u32,
                height: (y2 - y1) as u32,
            }
        }
        other => {
            return Err(Error::InvalidAction(format!(
                "unsupported computer action: {other}"
            )))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> AnthropicProvider {
        AnthropicProvider::new(AnthropicConfig {
            api_key: "test-key".into(),
            base_url: "http://127.0.0.1:9".into(),
            model: "claude-test".into(),
            max_tokens: 64,
        })
    }

    fn observation() -> Observation {
        Observation::new(vec![1, 2, 3], "image/jpeg", 1280, 800)
    }

    fn tool_use(id: &str, input: Value) -> Value {
        json!({ "type": "tool_use", "id": id, "name": "computer", "input": input })
    }

    fn result_ids(blocks: &[Value]) -> Vec<String> {
        blocks
            .iter()
            .filter(|b| b["type"] == "tool_result")
            .filter_map(|b| b["tool_use_id"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn supported_actions_map_to_their_own_variant() {
        assert_eq!(
            parse_tool_input(&json!({"action": "left_click", "coordinate": [10, 20]})).unwrap(),
            Action::Click {
                at: Point::new(10, 20),
                button: MouseButton::Left,
                double: false
            }
        );
        assert_eq!(
            parse_tool_input(&json!({"action": "right_click", "coordinate": [1, 2]})).unwrap(),
            Action::Click {
                at: Point::new(1, 2),
                button: MouseButton::Right,
                double: false
            }
        );
        assert_eq!(
            parse_tool_input(&json!({"action": "double_click", "coordinate": [3, 4]})).unwrap(),
            Action::Click {
                at: Point::new(3, 4),
                button: MouseButton::Left,
                double: true
            }
        );
        assert_eq!(
            parse_tool_input(
                &json!({"action": "left_click_drag", "start_coordinate": [0, 0], "coordinate": [9, 9]})
            )
            .unwrap(),
            Action::Drag {
                from: Point::new(0, 0),
                to: Point::new(9, 9)
            }
        );
        assert_eq!(
            parse_tool_input(&json!({"action": "type", "text": "hi"})).unwrap(),
            Action::Type {
                text: "hi".into(),
                interval_ms: 8
            }
        );
        assert_eq!(
            parse_tool_input(&json!({"action": "key", "text": "ctrl+l"})).unwrap(),
            Action::Key {
                combo: "ctrl+l".into()
            }
        );
        assert_eq!(
            parse_tool_input(&json!({"action": "wait", "duration": 1.5})).unwrap(),
            Action::Wait { ms: 1500 }
        );
        // Scroll direction decides the axis and the sign.
        assert_eq!(
            parse_tool_input(
                &json!({"action": "scroll", "coordinate": [5, 5], "scroll_direction": "up", "scroll_amount": 2})
            )
            .unwrap(),
            Action::Scroll {
                at: Point::new(5, 5),
                dx: 0,
                dy: -6
            }
        );
    }

    #[test]
    fn missing_arguments_are_refused_not_guessed() {
        // A click with no coordinate would land at (0,0) — top-left of the screen.
        for input in [
            json!({"action": "left_click"}),
            json!({"action": "mouse_move"}),
            json!({"action": "left_click_drag", "coordinate": [1, 1]}),
            json!({"action": "left_click", "coordinate": [1]}),
        ] {
            assert!(
                parse_tool_input(&input).is_err(),
                "{input} must not resolve to an action"
            );
        }
        assert!(parse_tool_input(&json!({})).is_err(), "no action at all");
    }

    #[test]
    fn unsupported_computer_actions_report_their_name() {
        // computer_20250124 exposes these; the platform has no Action for them.
        for action in ["left_mouse_down", "left_mouse_up", "cursor_position"] {
            let error = parse_tool_input(&json!({"action": action})).unwrap_err();
            let text = error.to_string();
            assert!(
                text.contains(action),
                "{action} should be named in the error so the model can correct itself, got {text}"
            );
        }
    }

    #[test]
    fn an_unsupported_tool_call_still_owes_a_result() {
        // This is the bug: the warning-and-drop path left the assistant turn's
        // tool_use with no tool_result, so the NEXT request was invalid and the
        // whole task died on a non-retryable 400.
        let mut engine = provider();
        let content = vec![
            tool_use("ok1", json!({"action": "left_click", "coordinate": [4, 4]})),
            tool_use("down1", json!({"action": "left_mouse_down"})),
            tool_use("ok2", json!({"action": "type", "text": "x"})),
        ];
        engine.messages.push(json!({"role": "user", "content": []}));
        engine
            .messages
            .push(json!({"role": "assistant", "content": content.clone()}));

        let turn = engine.record_assistant_turn(&content);
        assert!(matches!(turn, Turn::Act(Action::Click { .. })));
        // Three tool uses in history, nothing answered yet.
        assert_eq!(engine.unmatched_tool_uses().len(), 3);

        let blocks = engine.take_ack(&observation()).expect("an answer is owed");
        let ids = result_ids(&blocks);
        for id in ["ok1", "down1", "ok2"] {
            assert!(ids.contains(&id.to_string()), "{id} must be answered");
        }
        let rejected = blocks
            .iter()
            .find(|b| b["tool_use_id"] == "down1")
            .expect("the rejected call needs its result");
        assert_eq!(rejected["is_error"], true, "an error result, not silence");
        assert!(
            rejected["content"].to_string().contains("left_mouse_down"),
            "the reason has to reach the model: {}",
            rejected["content"]
        );

        // The invariant the API enforces: nothing in history left unanswered.
        engine
            .messages
            .push(json!({"role": "user", "content": blocks}));
        assert!(
            engine.unmatched_tool_uses().is_empty(),
            "every tool_use must have a tool_result before the next request"
        );
    }

    #[test]
    fn a_turn_of_only_unsupported_calls_acknowledges_before_anything_else() {
        let mut engine = provider();
        let content = vec![tool_use("d1", json!({"action": "left_mouse_down"}))];
        engine
            .messages
            .push(json!({"role": "assistant", "content": content.clone()}));
        assert!(matches!(
            engine.record_assistant_turn(&content),
            Turn::Acknowledge
        ));
        let blocks = engine.take_ack(&observation()).expect("owed");
        assert_eq!(result_ids(&blocks), vec!["d1".to_string()]);
        // The screen still travels with the answer, or the model repeats the mistake blind.
        assert!(
            blocks[0]["content"]
                .as_array()
                .map(|c| c.iter().any(|b| b["type"] == "image"))
                .unwrap_or(false),
            "the error result must carry the current screenshot"
        );
        engine
            .messages
            .push(json!({"role": "user", "content": blocks}));
        assert!(engine.unmatched_tool_uses().is_empty());
    }

    #[test]
    fn a_rejected_call_outranks_a_completion_marker_in_the_same_turn() {
        // Text-only handling would end the task and never answer the tool_use,
        // leaving the history invalid even though "Done" looked like success.
        let mut engine = provider();
        let content = vec![
            tool_use("d1", json!({"action": "left_mouse_up"})),
            json!({"type": "text", "text": "TASK_COMPLETE: all done"}),
        ];
        engine
            .messages
            .push(json!({"role": "assistant", "content": content.clone()}));
        assert!(matches!(
            engine.record_assistant_turn(&content),
            Turn::Acknowledge
        ));
        assert!(engine.take_ack(&observation()).is_some());
    }

    #[test]
    fn a_text_only_turn_still_reports_completion() {
        let mut engine = provider();
        let content = vec![json!({"type": "text", "text": "TASK_COMPLETE: done"})];
        assert!(matches!(
            engine.record_assistant_turn(&content),
            Turn::Report { .. }
        ));
        assert!(engine.take_ack(&observation()).is_none(), "nothing owed");
    }

    #[test]
    fn fallback_branch_closes_ui_elements_and_batch_prune_retains_latest_two() {
        let mut engine = provider().with_context_strategy(ContextStrategy::BatchPrune {
            trigger_turns: 20,
            keep_recent: 2,
        });
        let mut obs = observation();
        obs.ui_tree = Some("Root\n  Button \"Save\"".into());
        obs.ui_elements = Some("[0] Button \"Save\"".into());

        // Simulate 11 assistant+user cycles (22 messages), including fallback user turns.
        for _ in 0..11 {
            engine.messages.push(
                json!({ "role": "assistant", "content": [{ "type": "text", "text": "thinking" }] }),
            );
            engine.prepare_user_message(&obs);
        }

        let last_content = engine.messages.last().unwrap()["content"]
            .as_array()
            .unwrap();
        let joined: String = last_content
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("Element registry"),
            "fallback user turn must retain ui_elements: {joined}"
        );

        let live_images = engine
            .messages
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .filter(|b| b["type"] == "image")
            .count();
        assert_eq!(
            live_images, 2,
            "BatchPrune must keep the latest 2 screenshots"
        );
    }

    #[test]
    fn prompt_cache_strategy_injects_ephemeral_breakpoints() {
        let mut engine = provider().with_context_strategy(ContextStrategy::PromptCache);
        engine
            .messages
            .push(json!({ "role": "user", "content": [{ "type": "text", "text": "hi" }] }));
        let body = engine.request_body();
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn rejects_overflowing_coords_and_clamps_wait() {
        let wrap = (1i64 << 32) + 50;
        assert!(parse_tool_input(&json!({
            "action": "left_click",
            "coordinate": [wrap, 100]
        }))
        .is_err());
        assert_eq!(
            parse_tool_input(&json!({
                "action": "wait",
                "duration": 999.0
            }))
            .unwrap(),
            Action::Wait { ms: 60_000 }
        );
        assert_eq!(
            parse_tool_input(&json!({
                "action": "wait",
                "duration": -5.0
            }))
            .unwrap(),
            Action::Wait { ms: 0 }
        );
        assert!(parse_tool_input(&json!({
            "action": "scroll",
            "scroll_amount": i64::MAX
        }))
        .is_err());
    }

    #[test]
    fn computer_20260801_enables_zoom_parses_region_and_halts_batch_on_error() {
        let mut engine = provider().with_protocol(AnthropicComputerProtocol::V20260801);
        engine.display = (1280, 800);
        let body = engine.request_body();
        assert_eq!(body["tools"][0]["type"], "computer_20260801");
        assert_eq!(body["tools"][0]["enable_zoom"], true);

        let legacy = provider().with_protocol(AnthropicComputerProtocol::V20250124);
        let legacy_body = legacy.request_body();
        assert_eq!(legacy_body["tools"][0]["type"], "computer_20250124");
        assert!(legacy_body["tools"][0].get("enable_zoom").is_none());

        assert_eq!(
            parse_tool_input(&json!({"action": "zoom", "region": [100, 200, 420, 500]})).unwrap(),
            Action::Zoom {
                x: 100,
                y: 200,
                width: 320,
                height: 300,
            }
        );
        assert!(
            parse_tool_input(&json!({"action": "zoom", "region": [400, 200, 100, 500]})).is_err()
        );
        assert!(parse_tool_input(&json!({"action": "zoom", "region": [10, 20]})).is_err());

        // When an earlier action in the turn is rejected, skipped calls report halt-on-error.
        let content = vec![
            tool_use("ok1", json!({"action": "left_click", "coordinate": [4, 4]})),
            tool_use("bad1", json!({"action": "left_mouse_down"})),
            tool_use("ok2", json!({"action": "type", "text": "x"})),
        ];
        engine
            .messages
            .push(json!({"role": "assistant", "content": content.clone()}));
        let _ = engine.record_assistant_turn(&content);
        let blocks = engine.take_ack(&observation()).unwrap();
        let skipped = blocks.iter().find(|b| b["tool_use_id"] == "ok2").unwrap();
        assert_eq!(
            skipped["content"],
            "Not executed: an earlier action in this turn failed."
        );
    }
}
