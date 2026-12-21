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

/// Returns `true` when `base_url` points to a loopback address (`localhost`,
/// `127.0.0.1`, or `::1`), such as a local Ollama or LM Studio daemon that
/// requires no API key.
pub fn is_loopback_base_url(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    matches!(
        parsed.host_str().map(|h| h.to_ascii_lowercase()).as_deref(),
        Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
    )
}

impl System1Config {
    /// Resolve System 1 configuration from explicit override or environment.
    /// Returns `None` when disabled (default).
    pub fn resolve(override_model: Option<&str>, fallback: &OpenAiConfig) -> Option<Self> {
        let env_model = std::env::var("CUA_HUB_SYSTEM1_MODEL")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BROWSER_SYSTEM1_MODEL").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let model = override_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(env_model)?;

        let base_url = std::env::var("CUA_HUB_SYSTEM1_BASE_URL")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BROWSER_SYSTEM1_BASE_URL").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.base_url.clone());

        let api_key = std::env::var("CUA_HUB_SYSTEM1_API_KEY")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BROWSER_SYSTEM1_API_KEY").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.api_key.clone());

        let threshold = std::env::var("CUA_HUB_SYSTEM1_THRESHOLD")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BROWSER_SYSTEM1_THRESHOLD").ok())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|t| *t > 0.0 && *t <= 1.0)
            .unwrap_or(0.75);

        let max_candidates = std::env::var("CUA_HUB_SYSTEM1_MAX_CANDIDATES")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BROWSER_SYSTEM1_MAX_CANDIDATES").ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(50);

        Some(Self {
            model,
            base_url,
            api_key,
            threshold,
            max_candidates,
        })
    }

    /// Resolve global System 1 config for desktop + browser `run_flow(op="sub_goal")`
    /// using `CUA_HUB_SYSTEM1_*` (with fallback to `OPENAI_*` / `CUA_HUB_BASE_URL`).
    /// Loopback endpoints (e.g. `http://localhost:11434/v1` for Ollama) do not require an API key.
    pub fn resolve_global(
        override_model: Option<&str>,
        threshold_override: Option<f64>,
    ) -> Option<Self> {
        let env_model = std::env::var("CUA_HUB_SYSTEM1_MODEL")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BROWSER_SYSTEM1_MODEL").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let model = override_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(env_model)?;

        let base_url = std::env::var("CUA_HUB_SYSTEM1_BASE_URL")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_BASE_URL").ok())
            .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());

        let api_key = std::env::var("CUA_HUB_SYSTEM1_API_KEY")
            .ok()
            .or_else(|| std::env::var("CUA_HUB_API_KEY").ok())
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| is_loopback_base_url(&base_url).then(String::new))?;

        let threshold = threshold_override
            .filter(|t| *t > 0.0 && *t <= 1.0)
            .or_else(|| {
                std::env::var("CUA_HUB_SYSTEM1_THRESHOLD")
                    .ok()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|t| *t > 0.0 && *t <= 1.0)
            })
            .unwrap_or(0.80);

        Some(Self {
            model,
            base_url,
            api_key,
            threshold,
            max_candidates: 50,
        })
    }
}

/// Unified desktop (UIA `[index]`) + browser (CDP `[f0-N]`) routine action emitted
/// by the fast text-only System 1 model inside `run_flow(op="sub_goal")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnifiedSystem1Action {
    Click {
        selector: String,
        label: String,
    },
    Type {
        selector: String,
        text: String,
        label: String,
    },
    Key {
        combo: String,
    },
    Done {
        summary: String,
    },
}

/// Parse a unified System 1 JSON decision. Only routine `click`/`invoke`,
/// `type`/`set_value`, `key`, and `done` actions with `confidence >= threshold`
/// are accepted; anything else returns `None` so the host System 2 takes over.
pub fn parse_unified_system1_decision(
    content: &str,
    threshold: f64,
) -> Option<UnifiedSystem1Action> {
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
    let op = val
        .get("action")
        .or_else(|| val.get("op"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_ascii_lowercase();
    let label = val
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    match op.as_str() {
        "click" | "invoke" => {
            let selector = val.get("selector").and_then(|v| v.as_str())?.trim();
            if selector.is_empty() {
                return None;
            }
            Some(UnifiedSystem1Action::Click {
                selector: selector.to_string(),
                label,
            })
        }
        "type" | "set_value" => {
            let selector = val.get("selector").and_then(|v| v.as_str())?.trim();
            let text = val.get("text").and_then(|v| v.as_str())?;
            if selector.is_empty() {
                return None;
            }
            Some(UnifiedSystem1Action::Type {
                selector: selector.to_string(),
                text: text.to_string(),
                label,
            })
        }
        "key" | "press" => {
            let combo = val
                .get("combo")
                .or_else(|| val.get("key"))
                .and_then(|v| v.as_str())?
                .trim();
            if combo.is_empty() {
                return None;
            }
            Some(UnifiedSystem1Action::Key {
                combo: combo.to_string(),
            })
        }
        "done" => Some(UnifiedSystem1Action::Done {
            summary: val
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("sub_goal completed")
                .trim()
                .to_string(),
        }),
        _ => None,
    }
}

/// Ask the fast text-only System 1 model for the next routine step over up to 50
/// numbered desktop `[index]` or browser `[f0-N]` candidates (zero screenshots).
pub async fn decide_unified(
    http: &reqwest::Client,
    cfg: &System1Config,
    goal: &str,
    candidates_text: &str,
    history: &[String],
) -> Option<UnifiedSystem1Action> {
    let capped: String = candidates_text
        .lines()
        .take(cfg.max_candidates.min(50))
        .collect::<Vec<_>>()
        .join("\n");
    let wrapped = cua_core::security::wrap_untrusted_content("ui_candidates", &capped);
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
        "SUB_GOAL: {goal}\nCANDIDATES (top 50, text-only):\n{wrapped}\nRECENT:\n{recent}\n\
         Reply with ONE JSON object: {{\"action\":\"click|type|key|done\",\"selector\":\"index:N or f0-N\",\"label\":\"...\",\"text\":\"...\",\"combo\":\"...\",\"summary\":\"...\",\"confidence\":0.0..1.0}}."
    );
    let sys_msg = "Fast unified desktop+browser System-1 executor. Only output routine click/type/key/done with confidence >= threshold. Never click destructive/payment controls; if unsure return {\"action\":\"fallback\",\"confidence\":0.0}.";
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
    let mut req = http
        .post(&url)
        .json(&body)
        .timeout(std::time::Duration::from_secs(10));
    if !cfg.api_key.is_empty() {
        req = req.bearer_auth(&cfg.api_key);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: Value = resp.json().await.ok()?;
    let content = val["choices"][0]["message"]["content"].as_str()?;
    parse_unified_system1_decision(content, cfg.threshold)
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
    let mut req = http
        .post(&url)
        .json(&body)
        .timeout(std::time::Duration::from_secs(12));
    if !cfg.api_key.is_empty() {
        req = req.bearer_auth(&cfg.api_key);
    }
    let resp = req.send().await.ok()?;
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
    fn loopback_base_url_detection_accepts_local_and_rejects_remote() {
        assert!(is_loopback_base_url("http://localhost:11434/v1"));
        assert!(is_loopback_base_url("http://127.0.0.1:1234/v1"));
        assert!(is_loopback_base_url("http://[::1]:11434/v1"));
        assert!(!is_loopback_base_url("https://api.openai.com/v1"));
        assert!(!is_loopback_base_url("http://localhost.evil.com/v1"));
        assert!(!is_loopback_base_url("not-a-url"));
    }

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
        std::env::remove_var("CUA_HUB_SYSTEM1_MODEL");
        std::env::remove_var("CUA_HUB_BROWSER_SYSTEM1_MODEL");
        assert!(System1Config::resolve(None, &fb).is_none());
        let resolved = System1Config::resolve(Some("google/gemini-flash"), &fb).unwrap();
        assert_eq!(resolved.model, "google/gemini-flash");
        assert_eq!(resolved.api_key, "k1");
        assert!((resolved.threshold - 0.75).abs() < 1e-6);
        assert_eq!(resolved.max_candidates, 50);
    }

    #[test]
    fn unified_system1_parser_enforces_threshold_and_routine_ops() {
        assert_eq!(
            parse_unified_system1_decision(
                r#"{"action":"invoke","selector":"index:7","label":"Next","confidence":0.88}"#,
                0.80
            ),
            Some(UnifiedSystem1Action::Click {
                selector: "index:7".into(),
                label: "Next".into(),
            })
        );
        assert_eq!(
            parse_unified_system1_decision(
                r#"{"action":"set_value","selector":"index:3","text":"hello","label":"Search","confidence":0.91}"#,
                0.80
            ),
            Some(UnifiedSystem1Action::Type {
                selector: "index:3".into(),
                text: "hello".into(),
                label: "Search".into(),
            })
        );
        assert_eq!(
            parse_unified_system1_decision(
                r#"{"action":"done","summary":"filled","confidence":0.95}"#,
                0.80
            ),
            Some(UnifiedSystem1Action::Done {
                summary: "filled".into(),
            })
        );
        // Below threshold or unsupported op must fall back to System 2.
        assert!(parse_unified_system1_decision(
            r#"{"action":"click","selector":"index:7","confidence":0.79}"#,
            0.80
        )
        .is_none());
        assert!(parse_unified_system1_decision(
            r#"{"action":"shell","cmd":"rm -rf /","confidence":0.99}"#,
            0.80
        )
        .is_none());
    }
}
