//! Google Gemini GA `computer_use` vision provider (`generateContent` API).
//!
//! Uses Gemini's native `computer_use` tool (`environment: ENVIRONMENT_DESKTOP` or
//! `ENVIRONMENT_BROWSER`, optional `enable_prompt_injection_detection`) and maps
//! Gemini's `0..=1000` normalized grid coordinates onto the active screenshot space.
//! Any `safety_decision: require_confirmation` is escalated directly to
//! [`Action::CallUser`] and never auto-acknowledged without human review.

use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use cua_core::{
    Action, Engine, EngineKind, EngineTokenUsage, Error, MouseButton, Observation, Point, Result,
    StepRecord,
};
use serde_json::{json, Value};

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const DEFAULT_MODEL: &str = "gemini-3.8-flash";

/// Target execution environment reported to Gemini's `computer_use` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GeminiEnvironment {
    #[default]
    Desktop,
    Browser,
}

impl GeminiEnvironment {
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Desktop => "ENVIRONMENT_DESKTOP",
            Self::Browser => "ENVIRONMENT_BROWSER",
        }
    }

    pub fn from_env() -> Self {
        match std::env::var("CUA_HUB_GEMINI_ENVIRONMENT")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "browser" | "environment_browser" => Self::Browser,
            _ => Self::Desktop,
        }
    }
}

/// Configuration for the Google Gemini GA `computer_use` provider.
#[derive(Debug, Clone)]
pub struct GeminiConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub environment: GeminiEnvironment,
    pub enable_prompt_injection_detection: bool,
    pub max_output_tokens: u32,
}

impl GeminiConfig {
    /// Resolve from `GEMINI_API_KEY` or `GOOGLE_API_KEY`, optional `CUA_HUB_GEMINI_BASE_URL`,
    /// and model from `CUA_HUB_MODEL` / `GEMINI_MODEL` (default `gemini-3.8-flash`).
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .map_err(|_| {
                Error::Config("neither GEMINI_API_KEY nor GOOGLE_API_KEY is set".into())
            })?;
        let base_url = std::env::var("CUA_HUB_GEMINI_BASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let model = std::env::var("CUA_HUB_MODEL")
            .or_else(|_| std::env::var("GEMINI_MODEL"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let enable_prompt_injection_detection = !matches!(
            std::env::var("CUA_HUB_GEMINI_INJECTION_DETECTION")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "0" | "false" | "no" | "off"
        );
        Ok(Self {
            api_key,
            base_url,
            model,
            environment: GeminiEnvironment::from_env(),
            enable_prompt_injection_detection,
            max_output_tokens: 1024,
        })
    }

    pub fn with_model(mut self, model: Option<String>) -> Self {
        if let Some(m) = model {
            self.model = m;
        }
        self
    }
}

/// Stateful Google Gemini GA `computer_use` engine.
pub struct GeminiVisionEngine {
    http: reqwest::Client,
    config: GeminiConfig,
    contents: Vec<Value>,
    pending_calls: VecDeque<(String, Action)>,
    last_call_name: Option<String>,
    pending_note: Option<String>,
    started: bool,
    usage: EngineTokenUsage,
}

impl GeminiVisionEngine {
    pub fn new(config: GeminiConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self {
            http,
            config,
            contents: Vec::new(),
            pending_calls: VecDeque::new(),
            last_call_name: None,
            pending_note: None,
            started: false,
            usage: EngineTokenUsage::default(),
        }
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    pub fn request_body(&self) -> Value {
        json!({
            "contents": self.contents,
            "tools": [{
                "computer_use": {
                    "environment": self.config.environment.as_api_str(),
                    "enable_prompt_injection_detection": self.config.enable_prompt_injection_detection
                }
            }],
            "generationConfig": {
                "temperature": 0.0,
                "maxOutputTokens": self.config.max_output_tokens
            }
        })
    }

    fn append_turn_observation(&mut self, task: &str, obs: &Observation) {
        let img_part = json!({
            "inlineData": {
                "mimeType": obs.media_type,
                "data": obs.base64()
            }
        });
        if !self.started {
            let mut parts = vec![json!({
                "text": format!(
                    "TASK: {task}\nUse computer_use tool calls to complete the task. \
                     When done, reply without tool calls starting with `TASK_COMPLETE: <summary>`."
                )
            })];
            if !obs.image.is_empty() {
                parts.push(img_part);
            }
            if let Some(tree) = obs.ui_tree.as_deref().filter(|t| !t.trim().is_empty()) {
                parts.push(json!({
                    "text": cua_core::security::wrap_untrusted_content("ui_tree", tree)
                }));
            }
            self.contents
                .push(json!({ "role": "user", "parts": parts }));
            self.started = true;
            return;
        }

        if let Some(call_name) = self.last_call_name.take() {
            let note = self.pending_note.take().unwrap_or_else(|| "ok".into());
            let mut parts = vec![json!({
                "functionResponse": {
                    "name": call_name,
                    "response": { "status": note }
                }
            })];
            if !obs.image.is_empty() {
                parts.push(img_part);
            }
            self.contents
                .push(json!({ "role": "user", "parts": parts }));
        } else if !obs.image.is_empty() {
            self.contents.push(json!({
                "role": "user",
                "parts": [
                    { "text": "Continue with the task. Updated screen attached." },
                    img_part
                ]
            }));
        }
    }

    async fn send_with_retry(&self, body: &Value) -> Result<Value> {
        let url = format!(
            "{}/models/{}:generateContent",
            self.config.base_url.trim_end_matches('/'),
            self.config.model
        );
        let mut last_err = String::new();
        for attempt in 0..3u32 {
            let res = self
                .http
                .post(&url)
                .header("x-goog-api-key", &self.config.api_key)
                .json(body)
                .send()
                .await;
            match res {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    if status.is_success() {
                        return serde_json::from_str(&text)
                            .map_err(|e| Error::Provider(format!("invalid Gemini JSON: {e}")));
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
}

/// Convert a Gemini normalized `0..=1000` coordinate to an integer pixel coordinate
/// inside `0..dimension`.
pub fn denorm_coord(norm: f64, dimension: u32) -> i32 {
    if !norm.is_finite() || dimension == 0 {
        return 0;
    }
    let clamped = norm.clamp(0.0, 1000.0);
    ((clamped / 1000.0) * (dimension as f64)).round() as i32
}

/// Parse one Gemini GA `computer_use` `functionCall` (`{ "name": ..., "args": ... }`)
/// into a [`cua_core::Action`].
///
/// Any call carrying `args.safety_decision.decision == "require_confirmation"` is
/// unconditionally escalated to [`Action::CallUser`] so the human must approve it.
pub fn parse_gemini_function_call(call: &Value, width: u32, height: u32) -> Result<Action> {
    let name = call["name"]
        .as_str()
        .ok_or_else(|| Error::InvalidAction("Gemini functionCall missing `name`".into()))?;
    let args = &call["args"];

    if let Some(decision) = args["safety_decision"]["decision"].as_str() {
        if decision.eq_ignore_ascii_case("require_confirmation") {
            let explanation = args["safety_decision"]["explanation"]
                .as_str()
                .unwrap_or("Gemini safety policy requires explicit human confirmation")
                .to_string();
            return Ok(Action::CallUser {
                reason: "gemini_safety_confirmation".into(),
                prompt: format!("{name}: {explanation}"),
            });
        }
    }

    let pt = |xk: &str, yk: &str| -> Result<Point> {
        let x = args[xk]
            .as_f64()
            .ok_or_else(|| Error::InvalidAction(format!("{name} missing `{xk}`")))?;
        let y = args[yk]
            .as_f64()
            .ok_or_else(|| Error::InvalidAction(format!("{name} missing `{yk}`")))?;
        Ok(Point::new(denorm_coord(x, width), denorm_coord(y, height)))
    };

    match name {
        "click_at" => Ok(Action::Click {
            at: pt("x", "y")?,
            button: MouseButton::Left,
            double: false,
        }),
        "double_click_at" => Ok(Action::Click {
            at: pt("x", "y")?,
            button: MouseButton::Left,
            double: true,
        }),
        "right_click_at" => Ok(Action::Click {
            at: pt("x", "y")?,
            button: MouseButton::Right,
            double: false,
        }),
        "hover_at" => Ok(Action::Move { to: pt("x", "y")? }),
        "drag_and_drop" => Ok(Action::Drag {
            from: pt("x", "y")?,
            to: pt("destination_x", "destination_y")?,
        }),
        "type_text_at" => Ok(Action::Type {
            text: args["text"].as_str().unwrap_or_default().to_string(),
            interval_ms: 8,
        }),
        "key_combination" => {
            let combo = args["keys"]
                .as_str()
                .or_else(|| args["key"].as_str())
                .ok_or_else(|| Error::InvalidAction("key_combination missing `keys`".into()))?;
            Ok(Action::Key {
                combo: combo.to_string(),
            })
        }
        "scroll_at" | "scroll_document" => {
            let at = if args.get("x").is_some() && args.get("y").is_some() {
                pt("x", "y")?
            } else {
                Point::new((width / 2) as i32, (height / 2) as i32)
            };
            let dir = args["direction"].as_str().unwrap_or("down");
            let mag = args["magnitude"].as_i64().unwrap_or(400).clamp(1, 2000) as i32;
            let ticks = (mag / 100).max(1);
            let (dx, dy) = match dir.to_ascii_lowercase().as_str() {
                "up" => (0, -ticks),
                "down" => (0, ticks),
                "left" => (-ticks, 0),
                "right" => (ticks, 0),
                _ => (0, ticks),
            };
            Ok(Action::Scroll { at, dx, dy })
        }
        "wait_5_seconds" => Ok(Action::Wait { ms: 5_000 }),
        "zoom_region" | "zoom" => {
            let region = args["region"]
                .as_array()
                .ok_or_else(|| Error::InvalidAction(format!("{name} missing `region` array")))?;
            if region.len() != 4 {
                return Err(Error::InvalidAction(format!(
                    "{name} `region` must have 4 elements [x1, y1, x2, y2]"
                )));
            }
            let x1 = denorm_coord(region[0].as_f64().unwrap_or(0.0), width);
            let y1 = denorm_coord(region[1].as_f64().unwrap_or(0.0), height);
            let x2 = denorm_coord(region[2].as_f64().unwrap_or(0.0), width);
            let y2 = denorm_coord(region[3].as_f64().unwrap_or(0.0), height);
            if x2 <= x1 || y2 <= y1 {
                return Err(Error::InvalidAction(format!(
                    "{name} invalid region [{x1},{y1},{x2},{y2}]"
                )));
            }
            Ok(Action::Zoom {
                x: x1,
                y: y1,
                width: (x2 - x1) as u32,
                height: (y2 - y1) as u32,
            })
        }
        other => Err(Error::InvalidAction(format!(
            "unsupported Gemini computer_use call: {other}"
        ))),
    }
}

/// Extract queued actions or terminal text from a Gemini `generateContent` JSON response.
pub fn parse_gemini_response(
    resp: &Value,
    width: u32,
    height: u32,
) -> Result<(Vec<(String, Action)>, String)> {
    let parts = resp["candidates"][0]["content"]["parts"]
        .as_array()
        .ok_or_else(|| {
            Error::Provider("Gemini response missing candidates[0].content.parts".into())
        })?;
    let mut actions = Vec::new();
    let mut texts = Vec::new();
    for part in parts {
        if let Some(call) = part.get("functionCall") {
            let name = call["name"].as_str().unwrap_or("computer_use").to_string();
            let action = parse_gemini_function_call(call, width, height)?;
            actions.push((name, action));
        } else if let Some(t) = part["text"].as_str() {
            if !t.trim().is_empty() {
                texts.push(t.trim().to_string());
            }
        }
    }
    Ok((actions, texts.join("\n")))
}

#[async_trait]
impl Engine for GeminiVisionEngine {
    fn name(&self) -> &'static str {
        "gemini-computer-use"
    }

    fn kind(&self) -> EngineKind {
        EngineKind::Vision
    }

    fn token_usage(&self) -> Option<EngineTokenUsage> {
        Some(self.usage)
    }

    async fn on_action_result(&mut self, record: &StepRecord) {
        if let Some(note) = &record.note {
            self.pending_note = Some(note.clone());
        }
    }

    async fn next_action(
        &mut self,
        task: &str,
        observation: &Observation,
        _history: &[StepRecord],
    ) -> Result<Action> {
        if let Some((name, action)) = self.pending_calls.pop_front() {
            self.last_call_name = Some(name);
            return Ok(action);
        }

        self.append_turn_observation(task, observation);
        let body = self.request_body();
        let response = self.send_with_retry(&body).await?;

        if let Some(um) = response.get("usageMetadata") {
            let prompt_tokens = um["promptTokenCount"].as_u64().unwrap_or(0);
            let completion_tokens = um["candidatesTokenCount"].as_u64().unwrap_or(0);
            let total_tokens = um["totalTokenCount"]
                .as_u64()
                .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));
            self.usage.add(EngineTokenUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens,
                cache_read_tokens: um["cachedContentTokenCount"].as_u64().unwrap_or(0),
                cache_creation_tokens: 0,
            });
        }

        if let Some(model_content) = response["candidates"][0].get("content") {
            self.contents.push(model_content.clone());
        }

        let (calls, text) =
            parse_gemini_response(&response, observation.width, observation.height)?;
        if !calls.is_empty() {
            self.pending_calls.extend(calls);
            if let Some((name, action)) = self.pending_calls.pop_front() {
                self.last_call_name = Some(name);
                return Ok(action);
            }
        }

        if let Some(rest) = text.split("TASK_COMPLETE").nth(1) {
            let summary = rest.trim_start_matches([':', ' ']).trim().to_string();
            return Ok(Action::Done {
                summary: if summary.is_empty() {
                    "task complete".into()
                } else {
                    summary
                },
            });
        }
        if let Some(rest) = text.split("TASK_FAILED").nth(1) {
            let reason = rest.trim_start_matches([':', ' ']).trim().to_string();
            return Ok(Action::Fail {
                reason: if reason.is_empty() {
                    "model reported failure".into()
                } else {
                    reason
                },
            });
        }
        Ok(Action::Done {
            summary: if text.is_empty() {
                "completed".into()
            } else {
                text
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_request_body_sets_ga_computer_use_and_injection_detection() {
        let engine = GeminiVisionEngine::new(GeminiConfig {
            api_key: "k".into(),
            base_url: DEFAULT_BASE_URL.into(),
            model: "gemini-3.8-flash".into(),
            environment: GeminiEnvironment::Desktop,
            enable_prompt_injection_detection: true,
            max_output_tokens: 1024,
        });
        let body = engine.request_body();
        assert_eq!(
            body["tools"][0]["computer_use"]["environment"],
            "ENVIRONMENT_DESKTOP"
        );
        assert_eq!(
            body["tools"][0]["computer_use"]["enable_prompt_injection_detection"],
            true
        );
    }

    #[test]
    fn gemini_function_call_denormalizes_coords_zoom_and_escalates_safety_decision() {
        let click = parse_gemini_function_call(
            &json!({ "name": "click_at", "args": { "x": 500, "y": 250 } }),
            1280,
            800,
        )
        .unwrap();
        assert_eq!(
            click,
            Action::Click {
                at: Point::new(640, 200),
                button: MouseButton::Left,
                double: false,
            }
        );

        let zoom = parse_gemini_function_call(
            &json!({ "name": "zoom_region", "args": { "region": [100, 200, 600, 700] } }),
            1000,
            1000,
        )
        .unwrap();
        assert_eq!(
            zoom,
            Action::Zoom {
                x: 100,
                y: 200,
                width: 500,
                height: 500,
            }
        );

        // Safety confirmation must NEVER auto-execute: always escalates to CallUser!
        let gated = parse_gemini_function_call(
            &json!({
                "name": "click_at",
                "args": {
                    "x": 500,
                    "y": 500,
                    "safety_decision": {
                        "decision": "require_confirmation",
                        "explanation": "Final payment button"
                    }
                }
            }),
            1280,
            800,
        )
        .unwrap();
        assert!(matches!(
            gated,
            Action::CallUser { ref reason, ref prompt }
            if reason == "gemini_safety_confirmation" && prompt.contains("Final payment")
        ));
    }
}
