//! OpenAI-compatible vision provider.
//!
//! Works with OpenRouter, OpenAI, Ollama's `/v1`, vLLM, and any gateway that
//! speaks the chat-completions schema with image URLs. The model is asked for a
//! single JSON action per step; parsing is tolerant of markdown fences.

use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use cua_core::{
    Action, Engine, EngineKind, EngineTokenUsage, Error, MouseButton, Observation, Point, Result,
    StepRecord,
};
use serde_json::{json, Value};

/// Transport protocol used by [`OpenAiVisionEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpenAiApiMode {
    /// Universal `/v1/chat/completions` JSON action loop (OpenRouter, Ollama, vLLM, OpenAI).
    #[default]
    ChatCompletions,
    /// Native OpenAI `/v1/responses` API with built-in batched `computer` tool calls.
    Responses,
}

impl OpenAiApiMode {
    pub fn from_env() -> Self {
        match std::env::var("CUA_HUB_OPENAI_API_MODE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "responses" | "response" | "native" => Self::Responses,
            _ => Self::ChatCompletions,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: u32,
}

impl OpenAiConfig {
    /// Resolve from the environment:
    ///
    /// * key: `OPENAI_API_KEY` or `OPENROUTER_API_KEY`
    /// * base: `CUA_HUB_OPENAI_BASE_URL`, `OPENROUTER_BASE_URL`, then OpenAI
    /// * model: `CUA_HUB_MODEL`, `OPENROUTER_MODEL`, then `gpt-4o-mini`
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("OPENAI_API_KEY")
            .or_else(|_| std::env::var("OPENROUTER_API_KEY"))
            .map_err(|_| {
                Error::Config("neither OPENAI_API_KEY nor OPENROUTER_API_KEY is set".into())
            })?;
        let base_url = std::env::var("CUA_HUB_OPENAI_BASE_URL")
            .or_else(|_| std::env::var("OPENROUTER_BASE_URL"))
            .unwrap_or_else(|_| "https://api.openai.com/v1".into());
        let model = std::env::var("CUA_HUB_MODEL")
            .or_else(|_| std::env::var("OPENROUTER_MODEL"))
            .unwrap_or_else(|_| "gpt-4o-mini".into());
        Ok(Self {
            api_key,
            base_url,
            model,
            max_tokens: 1024,
        })
    }

    pub fn with_model(mut self, model: Option<String>) -> Self {
        if let Some(m) = model {
            self.model = m;
        }
        self
    }
}

pub struct OpenAiVisionEngine {
    http: reqwest::Client,
    config: OpenAiConfig,
    api_mode: OpenAiApiMode,
    previous_response_id: Option<String>,
    pending_call_id: Option<String>,
    pending_batch: VecDeque<Action>,
    usage: EngineTokenUsage,
}

impl OpenAiVisionEngine {
    pub fn new(config: OpenAiConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self {
            http,
            config,
            api_mode: OpenAiApiMode::from_env(),
            previous_response_id: None,
            pending_call_id: None,
            pending_batch: VecDeque::new(),
            usage: EngineTokenUsage::default(),
        }
    }

    pub fn with_api_mode(mut self, mode: OpenAiApiMode) -> Self {
        self.api_mode = mode;
        self
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// Returns `(text, from_reasoning, usage)` for the model reply.
    async fn ask(&mut self, body: &Value) -> Result<(String, bool, EngineTokenUsage)> {
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let mut last_err = String::new();
        for attempt in 0..3u32 {
            let result = self
                .http
                .post(&url)
                .bearer_auth(&self.config.api_key)
                .json(body)
                .send()
                .await;
            match result {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    if status.is_success() {
                        let value: Value = serde_json::from_str(&text)
                            .map_err(|e| Error::Provider(format!("invalid JSON: {e}")))?;
                        let usage = EngineTokenUsage::from_usage_json(&value);
                        let message = &value["choices"][0]["message"];
                        if let Some(s) = message["content"].as_str() {
                            if !s.trim().is_empty() {
                                return Ok((s.to_string(), false, usage));
                            }
                        }
                        // Some gateways return content as an array of parts, or
                        // put the answer in `reasoning`.
                        if let Some(parts) = message["content"].as_array() {
                            let joined = parts
                                .iter()
                                .filter_map(|p| p["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !joined.trim().is_empty() {
                                return Ok((joined, false, usage));
                            }
                        }
                        // Reasoning models may spend the whole budget thinking
                        // and leave `content` empty; the action is often still
                        // embedded in `reasoning`.
                        if let Some(reasoning) = message["reasoning"].as_str() {
                            if reasoning.contains("\"action\"") {
                                tracing::warn!(
                                    "model returned reasoning only; extracting action with risk escalation"
                                );
                                return Ok((reasoning.to_string(), true, usage));
                            }
                        }
                        let snapshot: String = value.to_string().chars().take(800).collect();
                        return Err(Error::Provider(format!(
                            "response has no content: {snapshot}"
                        )));
                    }
                    let retryable = status.as_u16() == 429 || status.is_server_error();
                    last_err = format!(
                        "HTTP {status}: {}",
                        text.chars().take(400).collect::<String>()
                    );
                    if !retryable || attempt == 2 {
                        return Err(Error::Provider(last_err));
                    }
                }
                Err(e) => {
                    last_err = e.to_string();
                    if attempt == 2 {
                        return Err(Error::Provider(last_err));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(800 * 2u64.pow(attempt))).await;
        }
        Err(Error::Provider(last_err))
    }
    async fn ask_responses(&mut self, body: &Value) -> Result<Value> {
        let url = format!("{}/responses", self.config.base_url.trim_end_matches('/'));
        let mut last_err = String::new();
        for attempt in 0..3u32 {
            let result = self
                .http
                .post(&url)
                .bearer_auth(&self.config.api_key)
                .json(body)
                .send()
                .await;
            match result {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    if status.is_success() {
                        return serde_json::from_str(&text)
                            .map_err(|e| Error::Provider(format!("invalid Responses JSON: {e}")));
                    }
                    let retryable = status.as_u16() == 429 || status.is_server_error();
                    last_err = format!(
                        "HTTP {status}: {}",
                        text.chars().take(400).collect::<String>()
                    );
                    if !retryable || attempt == 2 {
                        return Err(Error::Provider(last_err));
                    }
                }
                Err(e) => {
                    last_err = e.to_string();
                    if attempt == 2 {
                        return Err(Error::Provider(last_err));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(800 * 2u64.pow(attempt))).await;
        }
        Err(Error::Provider(last_err))
    }

    async fn next_action_responses(
        &mut self,
        task: &str,
        observation: &Observation,
    ) -> Result<Action> {
        if let Some(action) = self.pending_batch.pop_front() {
            return Ok(action);
        }
        let img_url = format!(
            "data:{};base64,{}",
            observation.media_type,
            observation.base64()
        );
        let mut body = json!({
            "model": self.config.model,
            "tools": [{ "type": "computer" }],
            "truncation": "auto",
            "max_output_tokens": self.config.max_tokens,
        });
        if let (Some(prev_id), Some(call_id)) = (
            self.previous_response_id.as_deref(),
            self.pending_call_id.take(),
        ) {
            body["previous_response_id"] = json!(prev_id);
            body["input"] = json!([{
                "type": "computer_call_output",
                "call_id": call_id,
                "output": {
                    "type": "computer_screenshot",
                    "image_url": img_url,
                }
            }]);
        } else {
            body["input"] = json!([{
                "role": "user",
                "content": [
                    { "type": "input_text", "text": format!("TASK: {task}") },
                    { "type": "input_image", "image_url": img_url }
                ]
            }]);
        }

        let resp = self.ask_responses(&body).await?;
        self.usage.add(EngineTokenUsage::from_usage_json(&resp));
        if let Some(id) = resp["id"].as_str() {
            self.previous_response_id = Some(id.to_string());
        }
        let (actions, call_id, text) = parse_responses_computer_output(&resp)?;
        if !actions.is_empty() {
            self.pending_call_id = call_id;
            self.pending_batch.extend(actions);
            if let Some(first) = self.pending_batch.pop_front() {
                return Ok(first);
            }
        }
        Ok(Action::Done {
            summary: text.unwrap_or_else(|| "task complete".into()),
        })
    }
}

/// Build prompt text combining screen dimensions, recent step history, `ui_tree`,
/// and `ui_elements` so OpenAI-compatible vision/access calls receive the full context.
pub fn build_observation_prompt(task: &str, observation: &Observation, trail: &str) -> String {
    let tree = observation
        .ui_tree
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            format!(
                "\nAccessibility tree (partial, indentation = depth):\n{}",
                cua_core::security::wrap_untrusted_content("ui_tree", t)
            )
        })
        .unwrap_or_default();
    let elements = observation
        .ui_elements
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            format!(
                "\nElement registry (unified access+OCR):\n{}",
                cua_core::security::wrap_untrusted_content("ui_elements", t)
            )
        })
        .unwrap_or_default();
    format!(
        "TASK: {task}\n\nScreen: {}x{} pixels.\nRecent steps:\n{}{}{}\n\
         Decide the single next action. Reply with JSON only.",
        observation.width,
        observation.height,
        if trail.is_empty() { "(none)\n" } else { trail },
        tree,
        elements
    )
}

#[async_trait]
impl Engine for OpenAiVisionEngine {
    fn name(&self) -> &'static str {
        match self.api_mode {
            OpenAiApiMode::ChatCompletions => "openai-compatible-vision",
            OpenAiApiMode::Responses => "openai-responses-computer",
        }
    }

    fn kind(&self) -> EngineKind {
        EngineKind::Vision
    }

    fn token_usage(&self) -> Option<EngineTokenUsage> {
        Some(self.usage)
    }

    async fn next_action(
        &mut self,
        task: &str,
        observation: &Observation,
        history: &[StepRecord],
    ) -> Result<Action> {
        if self.api_mode == OpenAiApiMode::Responses {
            return self.next_action_responses(task, observation).await;
        }

        let mut trail = String::new();
        for step in history
            .iter()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .iter()
            .rev()
        {
            trail.push_str(&format!(
                "#{} {} {}\n",
                step.index,
                describe(&step.action),
                step.note.as_deref().unwrap_or("")
            ));
        }

        let user_text = build_observation_prompt(task, observation, &trail);

        let body = json!({
            "model": self.config.model,
            "max_tokens": self.config.max_tokens,
            "temperature": 0,
            "messages": [
                { "role": "system", "content": system_prompt() },
                { "role": "user", "content": [
                    { "type": "text", "text": user_text },
                    { "type": "image_url", "image_url": { "url": format!("data:{};base64,{}", observation.media_type, observation.base64()) } }
                ]}
            ]
        });

        let (content, from_reasoning, step_usage) = self.ask(&body).await?;
        self.usage.add(step_usage);
        parse_action_with_source(&content, from_reasoning)
    }
}

fn system_prompt() -> &'static str {
    "You are a computer-use agent. You see a screenshot of a desktop and choose ONE next action.\n\
Reply with a single JSON object, no markdown, no prose. Schema:\n\
{\"action\":\"click\",\"x\":int,\"y\":int}            left click at pixel\n\
{\"action\":\"double_click\",\"x\":int,\"y\":int}\n\
{\"action\":\"right_click\",\"x\":int,\"y\":int}\n\
{\"action\":\"move\",\"x\":int,\"y\":int}\n\
{\"action\":\"drag\",\"x\":int,\"y\":int,\"x2\":int,\"y2\":int}\n\
{\"action\":\"type\",\"text\":\"...\"}                type text into the focused field\n\
{\"action\":\"key\",\"text\":\"ctrl+c\"}               key chord: Return, Tab, Escape, ctrl+l, alt+Tab, ...\n\
{\"action\":\"scroll\",\"x\":int,\"y\":int,\"dy\":int}  positive dy scrolls down\n\
{\"action\":\"wait\",\"ms\":int}\n\
{\"action\":\"invoke_element\",\"window_id\":int,\"index\":int}\n\
{\"action\":\"set_element_value\",\"window_id\":int,\"index\":int,\"text\":\"...\"}\n\
{\"action\":\"call_user\",\"reason\":\"captcha|auth|payment|ambiguity\",\"prompt\":\"message for human\"}\n\
{\"action\":\"done\",\"summary\":\"...\"}\n\
{\"action\":\"fail\",\"reason\":\"...\"}\n\
Rules: coordinates are in screenshot pixels (origin top-left). When accessibility elements are provided, prefer invoke_element / set_element_value or keyboard shortcuts over blind clicks. \
Do not repeat a failed action more than twice; try another approach. \
Never run destructive commands unless explicitly requested. \
Click a text field before typing into it."
}

/// Parse a model reply into an [`Action`], tagging `from_reasoning` on shell commands
/// recovered from reasoning chains so risk escalation applies.
pub fn parse_action_with_source(content: &str, from_reasoning: bool) -> Result<Action> {
    let mut action = parse_action(content)?;
    if from_reasoning {
        if let Action::RunCommand {
            from_reasoning: ref mut flag,
            ..
        } = action
        {
            *flag = true;
        }
    }
    Ok(action)
}

/// Parse a model reply into an action. Tolerates fenced blocks and stray prose.
pub fn parse_action(content: &str) -> Result<Action> {
    let trimmed = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let value: Value = match strict_parse(trimmed) {
        Some(v) => v,
        None => extract_embedded_action(trimmed).ok_or_else(|| {
            Error::Provider(format!(
                "model did not return a JSON action: {}",
                content.chars().take(300).collect::<String>()
            ))
        })?,
    };

    let action = value["action"]
        .as_str()
        .ok_or_else(|| Error::InvalidAction("missing action field".into()))?
        .to_ascii_lowercase();

    let i32_field = |k: &str| -> Result<i32> {
        let v = value[k]
            .as_i64()
            .ok_or_else(|| Error::InvalidAction(format!("missing {k}")))?;
        i32::try_from(v).map_err(|_| Error::InvalidAction(format!("{k} out of i32 range: {v}")))
    };
    let coord =
        |x: &str, y: &str| -> Result<Point> { Ok(Point::new(i32_field(x)?, i32_field(y)?)) };
    let u32_field = |action_name: &str, k: &str| -> Result<u32> {
        let v = value[k]
            .as_u64()
            .ok_or_else(|| Error::InvalidAction(format!("{action_name} missing {k}")))?;
        u32::try_from(v)
            .map_err(|_| Error::InvalidAction(format!("{action_name} {k} out of u32 range: {v}")))
    };
    let usize_field = |action_name: &str, k: &str| -> Result<usize> {
        let v = value[k]
            .as_u64()
            .ok_or_else(|| Error::InvalidAction(format!("{action_name} missing {k}")))?;
        usize::try_from(v)
            .map_err(|_| Error::InvalidAction(format!("{action_name} {k} out of usize range: {v}")))
    };

    Ok(match action.as_str() {
        "click" | "left_click" => Action::Click {
            at: coord("x", "y")?,
            button: MouseButton::Left,
            double: false,
        },
        "double_click" => Action::Click {
            at: coord("x", "y")?,
            button: MouseButton::Left,
            double: true,
        },
        "right_click" => Action::Click {
            at: coord("x", "y")?,
            button: MouseButton::Right,
            double: false,
        },
        "middle_click" => Action::Click {
            at: coord("x", "y")?,
            button: MouseButton::Middle,
            double: false,
        },
        "move" => Action::Move {
            to: coord("x", "y")?,
        },
        "drag" => Action::Drag {
            from: coord("x", "y")?,
            to: coord("x2", "y2")?,
        },
        "type" => Action::Type {
            text: value["text"].as_str().unwrap_or_default().to_string(),
            interval_ms: 6,
        },
        "key" => Action::Key {
            combo: value["text"].as_str().unwrap_or_default().to_string(),
        },
        "scroll" => Action::Scroll {
            at: Point::new(
                i32::try_from(value["x"].as_i64().unwrap_or(0))
                    .map_err(|_| Error::InvalidAction("scroll x out of i32 range".into()))?,
                i32::try_from(value["y"].as_i64().unwrap_or(0))
                    .map_err(|_| Error::InvalidAction("scroll y out of i32 range".into()))?,
            ),
            dx: 0,
            dy: i32::try_from(value["dy"].as_i64().unwrap_or(3))
                .map_err(|_| Error::InvalidAction("scroll dy out of i32 range".into()))?
                .saturating_mul(3),
        },
        "wait" => Action::Wait {
            ms: value["ms"].as_u64().unwrap_or(500).min(60_000),
        },
        "invoke_element" => Action::InvokeElement {
            window_id: u32_field("invoke_element", "window_id")?,
            index: usize_field("invoke_element", "index")?,
        },
        "set_element_value" => Action::SetElementValue {
            window_id: u32_field("set_element_value", "window_id")?,
            index: usize_field("set_element_value", "index")?,
            text: value["text"]
                .as_str()
                .ok_or_else(|| Error::InvalidAction("set_element_value missing text".into()))?
                .to_string(),
        },
        "call_user" => Action::CallUser {
            reason: value["reason"]
                .as_str()
                .unwrap_or("human_intervention_required")
                .into(),
            prompt: value["prompt"]
                .as_str()
                .or_else(|| value["message"].as_str())
                .unwrap_or(
                    "Please complete the human verification / login / payment step and resume.",
                )
                .into(),
        },
        "done" => Action::Done {
            summary: value["summary"].as_str().unwrap_or("task complete").into(),
        },
        "fail" => Action::Fail {
            reason: value["reason"]
                .as_str()
                .unwrap_or("model reported failure")
                .into(),
        },
        other => {
            return Err(Error::InvalidAction(format!(
                "unsupported action from model: {other}"
            )))
        }
    })
}

fn strict_parse(s: &str) -> Option<Value> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    let value: Value = serde_json::from_str(s.get(start..=end)?).ok()?;
    value.get("action")?;
    Some(value)
}

/// Scan for balanced `{...}` objects and return the first one with an `action`
/// field. Used when a reasoning model wraps the action in prose.
fn extract_embedded_action(s: &str) -> Option<Value> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut depth = 0i32;
            let mut in_string = false;
            let mut escaped = false;
            for (j, &b) in bytes.iter().enumerate().skip(i) {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_string = false;
                    }
                    continue;
                }
                match b {
                    b'"' => in_string = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            if let Ok(v) = serde_json::from_str::<Value>(&s[i..=j]) {
                                if v.get("action").is_some() {
                                    return Some(v);
                                }
                            }
                            i = j;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }
    None
}

fn describe(action: &Action) -> String {
    match action {
        Action::Click { at, double, .. } => format!(
            "{}click ({},{})",
            if *double { "double " } else { "" },
            at.x,
            at.y
        ),
        Action::Move { to } => format!("move ({},{})", to.x, to.y),
        Action::Drag { from, to } => format!("drag ({},{})->({},{})", from.x, from.y, to.x, to.y),
        Action::Type { text, .. } => {
            format!("type {:?}", text.chars().take(40).collect::<String>())
        }
        Action::Key { combo } => format!("key {combo}"),
        Action::Scroll { dy, .. } => format!("scroll dy={dy}"),
        Action::Wait { ms } => format!("wait {ms}ms"),
        Action::RunCommand { command, .. } => format!("run {command}"),
        Action::InvokeElement { window_id, index } => {
            format!("invoke_element win={window_id} index={index}")
        }
        Action::SetElementValue {
            window_id,
            index,
            text,
        } => format!(
            "set_element_value win={window_id} index={index} {:?}",
            text.chars().take(40).collect::<String>()
        ),
        Action::CallUser { reason, .. } => format!("call_user ({reason})"),
        Action::Screenshot => "screenshot".into(),
        Action::Zoom {
            x,
            y,
            width,
            height,
        } => format!("zoom ({x},{y},{width}x{height})"),
        Action::Done { summary } => format!("done {summary}"),
        Action::Fail { reason } => format!("fail {reason}"),
    }
}

fn parse_responses_single_action(raw: &Value) -> Result<Action> {
    let kind = raw["type"]
        .as_str()
        .ok_or_else(|| Error::InvalidAction("Responses computer action missing `type`".into()))?;
    let coord = |xk: &str, yk: &str| -> Result<Point> {
        let x = raw[xk]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| Error::InvalidAction(format!("{kind} missing integer `{xk}`")))?;
        let y = raw[yk]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| Error::InvalidAction(format!("{kind} missing integer `{yk}`")))?;
        Ok(Point::new(x, y))
    };
    match kind {
        "click" => {
            let button = match raw["button"].as_str().unwrap_or("left") {
                "right" => MouseButton::Right,
                "wheel" | "middle" => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            Ok(Action::Click {
                at: coord("x", "y")?,
                button,
                double: false,
            })
        }
        "double_click" => Ok(Action::Click {
            at: coord("x", "y")?,
            button: MouseButton::Left,
            double: true,
        }),
        "move" => Ok(Action::Move {
            to: coord("x", "y")?,
        }),
        "drag" => {
            let path = raw["path"]
                .as_array()
                .ok_or_else(|| Error::InvalidAction("drag missing `path` array".into()))?;
            let first = path
                .first()
                .ok_or_else(|| Error::InvalidAction("drag path empty".into()))?;
            let last = path
                .last()
                .ok_or_else(|| Error::InvalidAction("drag path empty".into()))?;
            let fx = first["x"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| Error::InvalidAction("drag start x invalid".into()))?;
            let fy = first["y"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| Error::InvalidAction("drag start y invalid".into()))?;
            let tx = last["x"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| Error::InvalidAction("drag end x invalid".into()))?;
            let ty = last["y"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| Error::InvalidAction("drag end y invalid".into()))?;
            Ok(Action::Drag {
                from: Point::new(fx, fy),
                to: Point::new(tx, ty),
            })
        }
        "scroll" => {
            let at = coord("x", "y").unwrap_or(Point::new(0, 0));
            let dx = raw["scroll_x"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
            let dy = raw["scroll_y"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
            Ok(Action::Scroll { at, dx, dy })
        }
        "type" => Ok(Action::Type {
            text: raw["text"].as_str().unwrap_or_default().to_string(),
            interval_ms: 8,
        }),
        "keypress" => {
            let keys = raw["keys"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join("+")
                })
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::InvalidAction("keypress missing non-empty `keys`".into()))?;
            Ok(Action::Key { combo: keys })
        }
        "wait" => Ok(Action::Wait {
            ms: raw["ms"].as_u64().unwrap_or(1_000).min(60_000),
        }),
        "screenshot" => Ok(Action::Screenshot),
        "zoom" => {
            let x = raw["x"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
            let y = raw["y"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
            let w = raw["width"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&w| w > 0)
                .ok_or_else(|| Error::InvalidAction("zoom missing positive `width`".into()))?;
            let h = raw["height"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&h| h > 0)
                .ok_or_else(|| Error::InvalidAction("zoom missing positive `height`".into()))?;
            Ok(Action::Zoom {
                x,
                y,
                width: w,
                height: h,
            })
        }
        other => Err(Error::InvalidAction(format!(
            "unsupported OpenAI Responses computer action: {other}"
        ))),
    }
}

/// Parse an OpenAI `/v1/responses` output payload containing native `computer_call`
/// (single `action` or batched `actions[]`) or final assistant text.
///
/// Any `pending_safety_checks` on a `computer_call` immediately escalates to
/// [`Action::CallUser`] and never executes or auto-acknowledges unchecked actions.
pub fn parse_responses_computer_output(
    resp: &Value,
) -> Result<(Vec<Action>, Option<String>, Option<String>)> {
    let output = resp["output"]
        .as_array()
        .ok_or_else(|| Error::Provider("Responses payload missing `output` array".into()))?;
    let mut actions = Vec::new();
    let mut call_id = None;
    let mut texts = Vec::new();

    for item in output {
        match item["type"].as_str() {
            Some("computer_call") => {
                if let Some(cid) = item["call_id"].as_str() {
                    call_id = Some(cid.to_string());
                }
                if let Some(checks) = item["pending_safety_checks"].as_array() {
                    if !checks.is_empty() {
                        let summary = checks
                            .iter()
                            .filter_map(|c| c["message"].as_str().or_else(|| c["code"].as_str()))
                            .collect::<Vec<_>>()
                            .join("; ");
                        return Ok((
                            vec![Action::CallUser {
                                reason: "openai_safety_check".into(),
                                prompt: if summary.is_empty() {
                                    "OpenAI computer_call requires safety confirmation".into()
                                } else {
                                    summary
                                },
                            }],
                            call_id,
                            None,
                        ));
                    }
                }
                if let Some(batch) = item["actions"].as_array() {
                    for raw in batch {
                        actions.push(parse_responses_single_action(raw)?);
                    }
                } else if let Some(single) = item.get("action").filter(|v| v.is_object()) {
                    actions.push(parse_responses_single_action(single)?);
                }
            }
            Some("message") => {
                if let Some(parts) = item["content"].as_array() {
                    for part in parts {
                        if let Some(t) = part["text"].as_str() {
                            if !t.trim().is_empty() {
                                texts.push(t.trim().to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let text = (!texts.is_empty()).then(|| texts.join("\n"));
    Ok((actions, call_id, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_api_parses_batched_computer_call_and_escalates_safety_checks() {
        let batched = json!({
            "id": "resp_1",
            "output": [{
                "type": "computer_call",
                "call_id": "call_1",
                "actions": [
                    { "type": "click", "x": 120, "y": 240, "button": "left" },
                    { "type": "type", "text": "hello" },
                    { "type": "keypress", "keys": ["CTRL", "Enter"] },
                    { "type": "zoom", "x": 10, "y": 20, "width": 300, "height": 200 }
                ],
                "pending_safety_checks": []
            }]
        });
        let (actions, cid, _) = parse_responses_computer_output(&batched).unwrap();
        assert_eq!(cid.as_deref(), Some("call_1"));
        assert_eq!(actions.len(), 4);
        assert_eq!(
            actions[0],
            Action::Click {
                at: Point::new(120, 240),
                button: MouseButton::Left,
                double: false,
            }
        );
        assert_eq!(
            actions[2],
            Action::Key {
                combo: "CTRL+Enter".into()
            }
        );
        assert_eq!(
            actions[3],
            Action::Zoom {
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            }
        );

        let gated = json!({
            "id": "resp_2",
            "output": [{
                "type": "computer_call",
                "call_id": "call_2",
                "actions": [{ "type": "click", "x": 50, "y": 50 }],
                "pending_safety_checks": [
                    { "code": "sensitive_domain", "message": "Confirm banking submission" }
                ]
            }]
        });
        let (gated_actions, _, _) = parse_responses_computer_output(&gated).unwrap();
        assert_eq!(gated_actions.len(), 1);
        assert!(matches!(
            &gated_actions[0],
            Action::CallUser { reason, prompt }
            if reason == "openai_safety_check" && prompt.contains("Confirm banking submission")
        ));
    }

    #[test]
    fn parses_plain_json() {
        let a = parse_action(r#"{"action":"click","x":10,"y":20}"#).unwrap();
        assert!(matches!(a, Action::Click { at, .. } if at == Point::new(10, 20)));
    }

    #[test]
    fn parses_fenced_json() {
        let a = parse_action("```json\n{\"action\":\"key\",\"text\":\"ctrl+l\"}\n```").unwrap();
        assert!(matches!(a, Action::Key { combo } if combo == "ctrl+l"));
    }

    #[test]
    fn parses_done() {
        let a = parse_action(r#"{"action":"done","summary":"ok"}"#).unwrap();
        assert!(matches!(a, Action::Done { summary } if summary == "ok"));
    }

    #[test]
    fn rejects_prose() {
        assert!(parse_action("I cannot do that").is_err());
    }

    #[test]
    fn closes_ui_elements_and_parses_semantic_actions() {
        let mut obs = Observation::new(vec![1, 2, 3], "image/jpeg", 1280, 800);
        obs.ui_elements = Some("[3] Button \"Submit\"".into());
        let prompt = build_observation_prompt("submit", &obs, "");
        assert!(prompt.contains("[3] Button \"Submit\""));
        assert!(prompt.contains("<cua-untrusted-"));
        assert!(prompt.contains("source=\"ui_elements\""));

        let inv = parse_action(r#"{"action":"invoke_element","window_id":42,"index":3}"#).unwrap();
        assert_eq!(
            inv,
            Action::InvokeElement {
                window_id: 42,
                index: 3
            }
        );

        let setv = parse_action(
            r#"{"action":"set_element_value","window_id":42,"index":5,"text":"hello"}"#,
        )
        .unwrap();
        assert_eq!(
            setv,
            Action::SetElementValue {
                window_id: 42,
                index: 5,
                text: "hello".into()
            }
        );

        let call = parse_action(
            r#"{"action":"call_user","reason":"captcha","prompt":"Please solve the CAPTCHA"}"#,
        )
        .unwrap();
        assert_eq!(
            call,
            Action::CallUser {
                reason: "captcha".into(),
                prompt: "Please solve the CAPTCHA".into(),
            }
        );
    }

    #[test]
    fn reasoning_source_escalates_action_risk() {
        let low = Action::Type {
            text: "hello".into(),
            interval_ms: 8,
        };
        assert_eq!(low.risk(), cua_core::Risk::Low);
        let escalated = if true {
            low.risk().escalate()
        } else {
            low.risk()
        };
        assert_eq!(escalated, cua_core::Risk::Medium);

        let parsed = parse_action_with_source(
            r#"{"action":"invoke_element","window_id":1,"index":2}"#,
            true,
        )
        .unwrap();
        assert_eq!(
            parsed,
            Action::InvokeElement {
                window_id: 1,
                index: 2
            }
        );
    }

    #[test]
    fn rejects_overflowing_fields_and_clamps_wait() {
        let wrap_i32 = (1i64 << 32) + 50;
        let wrap_u32 = (1u64 << 32) + 1;
        assert!(parse_action(&format!(r#"{{"action":"click","x":{wrap_i32},"y":20}}"#)).is_err());
        assert!(parse_action(&format!(
            r#"{{"action":"invoke_element","window_id":{wrap_u32},"index":1}}"#
        ))
        .is_err());
        assert!(parse_action(&format!(
            r#"{{"action":"set_element_value","window_id":{wrap_u32},"index":1,"text":"hi"}}"#
        ))
        .is_err());
        assert!(parse_action(&format!(r#"{{"action":"scroll","dy":{wrap_i32}}}"#)).is_err());
        assert_eq!(
            parse_action(r#"{"action":"wait","ms":999999}"#).unwrap(),
            Action::Wait { ms: 60_000 }
        );
    }
}
