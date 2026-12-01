//! System 1 / System 2 fast-decision helper for `browser_task`.
//!
//! System 1 handles routine `click`, `type`, and `press` steps using a fast,
//! text-only decision model over compact `[f0-N]` accessibility candidates.
//! Anything below `threshold`, any terminal/navigation/eval action, or any API
//! failure automatically falls back to System 2 without lowering any risk gate.

use serde_json::{json, Value};

use crate::agent::{parse_browser_action, BrowserAction, BrowserTokenUsage};
use crate::cdp::PageSummary;
use cua_engine_vision::OpenAiConfig;

#[derive(Debug, Clone)]
pub struct System1Config {
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub threshold: f64,
    pub max_candidates: usize,
}

impl System1Config {
    /// Resolve System 1 configuration from explicit override or environment.
    /// Returns `None` when disabled (default).
    pub fn resolve(override_model: Option<&str>, fallback: &OpenAiConfig) -> Option<Self> {
        let env_model = std::env::var("CUA_HUB_BROWSER_SYSTEM1_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let model = override_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(env_model)?;

        let base_url = std::env::var("CUA_HUB_BROWSER_SYSTEM1_BASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.base_url.clone());

        let api_key = std::env::var("CUA_HUB_BROWSER_SYSTEM1_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.api_key.clone());

        let threshold = std::env::var("CUA_HUB_BROWSER_SYSTEM1_THRESHOLD")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|t| *t > 0.0 && *t <= 1.0)
            .unwrap_or(0.75);

        let max_candidates = std::env::var("CUA_HUB_BROWSER_SYSTEM1_MAX_CANDIDATES")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(60);

        Some(Self {
            model,
            base_url,
            api_key,
            threshold,
            max_candidates,
        })
    }
}

/// Parse a System 1 model response and accept it ONLY when:
/// 1. It carries a numeric `confidence >= threshold` (or defaults to `1.0` only if omitted? Require >= threshold; default 0.0 if missing),
/// 2. The action is strictly a routine local UI step (`Click`, `Type`, `Press`).
pub fn parse_system1_decision(content: &str, threshold: f64) -> Option<BrowserAction> {
    let trimmed = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```");
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    let val: Value = serde_json::from_str(trimmed.get(start..=end)?).ok()?;
    let confidence = val
        .get("confidence")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if confidence < threshold {
        return None;
    }
    let action = parse_browser_action(trimmed.get(start..=end)?).ok()?;
    match action {
        BrowserAction::Click { .. } | BrowserAction::Type { .. } | BrowserAction::Press { .. } => {
            Some(action)
        }
        _ => None,
    }
}

/// Ask the fast System 1 text model for a single routine step. Returns `None` on
/// any failure or low-confidence reply so `run_task` cleanly falls back to System 2.
pub async fn decide(
    http: &reqwest::Client,
    cfg: &System1Config,
    task: &str,
    page: &PageSummary,
    history: &[String],
) -> Option<(BrowserAction, BrowserTokenUsage)> {
    let ax_lines: String = page
        .ax
        .lines()
        .take(cfg.max_candidates)
        .collect::<Vec<_>>()
        .join("\n");
    let ax_wrapped = cua_core::security::wrap_untrusted_content("browser_ax", &ax_lines);
    let recent: String = history
        .iter()
        .rev()
        .take(4)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let user_msg = format!(
        "TASK: {task}\nURL: {}\nAX CANDIDATES:\n{ax_wrapped}\nRECENT:\n{recent}\n\
         Pick ONE click, type, or press JSON with \"confidence\" (0..1).",
        page.url
    );
    let sys_msg = "Fast browser System-1 selector. Reply with ONE JSON object containing \
        \"action\" (`click`|`type`|`press`), target `selector` (prefer `f0-N`), optional `text`/`key`, \
        and numeric `confidence` (0.0-1.0). If unsure, navigate/eval/done/captcha needed, return {\"confidence\":0.0,\"action\":\"wait\"}.";

    let body = json!({
        "model": cfg.model,
        "max_tokens": 160,
        "temperature": 0,
        "messages": [
            { "role": "system", "content": sys_msg },
            { "role": "user", "content": user_msg }
        ]
    });
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .bearer_auth(&cfg.api_key)
        .json(&body)
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: Value = resp.json().await.ok()?;
    let usage = BrowserTokenUsage::from_response(&val);
    let content = val["choices"][0]["message"]["content"].as_str()?;
    let action = parse_system1_decision(content, cfg.threshold)?;
    Some((action, usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system1_only_accepts_high_confidence_routine_actions() {
        assert_eq!(
            parse_system1_decision(
                r#"{"action":"click","selector":"f0-42","confidence":0.92}"#,
                0.75
            ),
            Some(BrowserAction::Click {
                selector: "f0-42".into()
            })
        );
        assert!(parse_system1_decision(
            r#"{"action":"click","selector":"f0-42","confidence":0.60}"#,
            0.75
        )
        .is_none());
        assert!(parse_system1_decision(
            r#"{"action":"eval","script":"alert(1)","confidence":0.99}"#,
            0.75
        )
        .is_none());
        assert!(parse_system1_decision(
            r#"{"action":"done","summary":"ok","confidence":0.99}"#,
            0.75
        )
        .is_none());
    }

    #[test]
    fn system1_config_defaults_off_and_resolves_override() {
        let fb = OpenAiConfig {
            api_key: "k1".into(),
            base_url: "https://example.com/v1".into(),
            model: "sys2".into(),
            max_tokens: 700,
        };
        std::env::remove_var("CUA_HUB_BROWSER_SYSTEM1_MODEL");
        assert!(System1Config::resolve(None, &fb).is_none());
        let resolved = System1Config::resolve(Some("google/gemini-flash"), &fb).unwrap();
        assert_eq!(resolved.model, "google/gemini-flash");
        assert_eq!(resolved.api_key, "k1");
        assert!((resolved.threshold - 0.75).abs() < 1e-6);
    }
}
