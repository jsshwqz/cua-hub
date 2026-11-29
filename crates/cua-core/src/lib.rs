//! Core abstractions shared by every cua-hub crate.
//!
//! The platform is built around three ideas:
//!
//! * [`Action`] — a normalized, engine-agnostic description of something to do
//!   with mouse / keyboard / screen.
//! * [`Observation`] — what the agent can "see" at a given step.
//! * [`Engine`] — a strategy that turns (task, observation) into an [`Action`].

pub mod action;
pub mod error;
pub mod observation;
pub mod policy;
pub mod security;
pub mod state;

pub use action::{Action, MouseButton, Point, Risk, ShellKind};
pub use error::{Error, Result};
pub use observation::Observation;
pub use policy::Effect;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Which engine produced (or should handle) a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    /// Screenshot -> vision-language model -> action. Universal fallback.
    Vision,
    /// OS accessibility tree (Windows UIA / Linux AT-SPI2). Fast and precise.
    Access,
    /// Browser automation over CDP.
    Browser,
    /// Generated shell/PowerShell scripts for deterministic work.
    Code,
}

impl EngineKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EngineKind::Vision => "vision",
            EngineKind::Access => "access",
            EngineKind::Browser => "browser",
            EngineKind::Code => "code",
        }
    }
}

/// One step of an agent run, kept for logging and for model context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRecord {
    pub index: u32,
    pub action: Action,
    /// Free-form note: engine reasoning, execution outcome, error text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Model->input multiplier used when the action ran, so replays land on the
    /// same pixels even if the screen or screenshot budget changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_scale: Option<f32>,
    pub at: chrono::DateTime<chrono::Utc>,
}

impl StepRecord {
    pub fn new(index: u32, action: Action) -> Self {
        Self {
            index,
            action,
            note: None,
            input_scale: None,
            at: chrono::Utc::now(),
        }
    }
}

/// Normalized LLM token usage returned by an [`Engine`] across a step or run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineTokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
}

impl EngineTokenUsage {
    /// Extract OpenAI or Anthropic token usage counters from a JSON API response.
    pub fn from_usage_json(v: &serde_json::Value) -> Self {
        let u = &v["usage"];
        let prompt = u["prompt_tokens"]
            .as_u64()
            .or_else(|| u["input_tokens"].as_u64())
            .unwrap_or(0);
        let completion = u["completion_tokens"]
            .as_u64()
            .or_else(|| u["output_tokens"].as_u64())
            .unwrap_or(0);
        let cache_read = u["cache_read_input_tokens"]
            .as_u64()
            .or_else(|| u["prompt_tokens_details"]["cached_tokens"].as_u64())
            .unwrap_or(0);
        let cache_creation = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        let total = u["total_tokens"]
            .as_u64()
            .unwrap_or(prompt.saturating_add(completion));
        Self {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: total,
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_creation,
        }
    }

    pub fn add(&mut self, other: Self) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
    }
}

/// Execution telemetry ledger attached to completed/paused [`RunReport`] and [`BrowserReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLedger {
    pub started_at: String,
    pub ended_at: String,
    pub duration_ms: u64,
    pub token_usage: EngineTokenUsage,
    pub blocked_actions: u32,
    pub human_pauses: u32,
    pub healed_elements: u32,
}

/// A strategy that decides the next action given the task and current screen.
#[async_trait]
pub trait Engine: Send + Sync {
    fn name(&self) -> &'static str;
    fn kind(&self) -> EngineKind;

    /// Decide and return the next action.
    ///
    /// Implementations may keep internal conversation state; `history` is
    /// provided for stateless engines and for logging context.
    async fn next_action(
        &mut self,
        task: &str,
        observation: &Observation,
        history: &[StepRecord],
    ) -> Result<Action>;

    /// Optional hook called after the action was executed (or attempted).
    async fn on_action_result(&mut self, _record: &StepRecord) {}

    /// Cumulative token usage tracked by this engine instance, if supported.
    fn token_usage(&self) -> Option<EngineTokenUsage> {
        None
    }
}
