//! The confirmation gate, shared by every engine's execution path.
//!
//! It lives here rather than in the CLI because an engine that loops on its own
//! (the browser: plan, act, observe) has to consult the same gate as the one the
//! CLI applies to a single `Action`. Duplicating the ladder is how two entry points
//! end up disagreeing about what `--yes` buys.

use serde::{Deserialize, Serialize};
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::pin::Pin;

use crate::Risk;

/// What an action visibly did, judged from state read back off the target.
///
/// A pattern call or a click answering successfully only means the request was
/// processed. The audits found a panel button that answered and opened nothing, and a
/// page click that reported `OK` while the DOM stayed still -- both were reported as
/// success, and callers that trusted it failed silently. The verdict is read back from
/// the thing itself, so "answered and something moved" is never again the same word as
/// "answered".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// A readable state of the target differs from before the action.
    Changed,
    /// Every readable state is identical to before the action.
    Unchanged,
    /// Too little was readable to claim either way.
    Unverifiable,
}

impl Effect {
    /// The word a caller sees, and the word the documentation describes.
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Changed => "changed",
            Effect::Unchanged => "unchanged",
            Effect::Unverifiable => "unverifiable",
        }
    }
}

/// An async approval hook: given what is about to happen and how risky it is, say
/// whether the caller may proceed. MCP wires this to a client elicitation.
pub type Approver = std::sync::Arc<
    dyn Fn(Risk, String) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync,
>;

/// A refusal, phrased for whoever has to act on it: it names the switch that would
/// have allowed the action, because a gate whose stated escape does not work teaches
/// callers to set every switch at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked(pub String);

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Blocked {}

/// Environment variable holding comma-separated command prefixes
/// that are pre-approved without setting the blunt `allow_high` flag.
pub const ALLOW_PREFIXES_ENV: &str = "CUA_HUB_ALLOW_PREFIXES";

/// Shell metacharacters forbidden anywhere in a pre-approved prefix or in a
/// command matching one. Even quoted, refusing them ensures no chain, pipe,
/// redirect, substitution, or control-byte bypass can piggyback on a prefix.
const FORBIDDEN_PREAPPROVAL_CHARS: &[char] = &[
    ';', '|', '&', '<', '>', '`', '$', '(', ')', '{', '}', '\r', '\n', '\0', '\x1b',
];

/// Wrappers, shells, and general script interpreters that can never serve as a
/// pre-approved prefix head because they execute arbitrary nested code.
const FORBIDDEN_PREAPPROVAL_HEADS: &[&str] = &[
    "sudo",
    "doas",
    "env",
    "cmd",
    "cmd.exe",
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "pwsh",
    "pwsh.exe",
    "powershell",
    "powershell.exe",
    "python",
    "python3",
    "node",
    "deno",
    "bun",
    "perl",
    "ruby",
    "eval",
    "exec",
    "iex",
    "invoke-expression",
];

/// Flags that introduce obfuscated or inline code execution.
const FORBIDDEN_PREAPPROVAL_FLAGS: &[&str] = &[
    "-encodedcommand",
    "-enc",
    "-command",
    "-c",
    "/c",
    "iex",
    "invoke-expression",
];

fn has_traversal_segment(token: &str) -> bool {
    token == ".." || token.split(['/', '\\']).any(|seg| seg == "..")
}

/// Returns `true` when `prefix` is safe to register as a named command
/// pre-approval entry.
pub fn is_valid_allow_prefix(prefix: &str) -> bool {
    let trimmed = prefix.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| FORBIDDEN_PREAPPROVAL_CHARS.contains(&c) || matches!(c, '*' | '?'))
    {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(head) = tokens.first() else {
        return false;
    };
    let head_lower = head.to_ascii_lowercase();
    if matches!(head_lower.as_str(), "/" | "\\" | "~" | ".")
        || FORBIDDEN_PREAPPROVAL_HEADS.contains(&head_lower.as_str())
    {
        return false;
    }
    !tokens.iter().any(|tok| {
        let lower = tok.to_ascii_lowercase();
        has_traversal_segment(tok) || FORBIDDEN_PREAPPROVAL_FLAGS.contains(&lower.as_str())
    })
}

/// Parse a comma-separated list of command prefixes, keeping only entries
/// accepted by [`is_valid_allow_prefix`].
pub fn parse_allow_prefixes(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| is_valid_allow_prefix(entry))
        .map(|entry| entry.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// Load pre-approved command prefixes from `CUA_HUB_ALLOW_PREFIXES`.
pub fn allow_prefixes_from_env() -> Vec<String> {
    std::env::var(ALLOW_PREFIXES_ENV)
        .map(|raw| parse_allow_prefixes(&raw))
        .unwrap_or_default()
}

/// Match `command` against `allowed_prefixes` on whole-token boundaries.
///
/// The command head is matched ASCII case-insensitively (for Windows parity)
/// and subsequent prefix tokens must match exactly. Commands containing shell
/// operators, redirects, substitutions, newlines, traversal (`..`), or
/// inline/encoded-exec flags never match.
pub fn command_matches_prefix(command: &str, allowed_prefixes: &[String]) -> bool {
    if allowed_prefixes.is_empty() {
        return false;
    }
    let trimmed = command.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| FORBIDDEN_PREAPPROVAL_CHARS.contains(&c))
    {
        return false;
    }
    let cmd_tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if cmd_tokens.is_empty() {
        return false;
    }
    if cmd_tokens.iter().any(|tok| {
        let lower = tok.to_ascii_lowercase();
        has_traversal_segment(tok) || FORBIDDEN_PREAPPROVAL_FLAGS.contains(&lower.as_str())
    }) {
        return false;
    }
    let head_lower = cmd_tokens[0].to_ascii_lowercase();
    if FORBIDDEN_PREAPPROVAL_HEADS.contains(&head_lower.as_str()) {
        return false;
    }

    allowed_prefixes.iter().any(|prefix| {
        if !is_valid_allow_prefix(prefix) {
            return false;
        }
        let prefix_tokens: Vec<&str> = prefix.split_whitespace().collect();
        if cmd_tokens.len() < prefix_tokens.len() {
            return false;
        }
        cmd_tokens[0].eq_ignore_ascii_case(prefix_tokens[0])
            && cmd_tokens[1..prefix_tokens.len()] == prefix_tokens[1..]
    })
}

/// Decide and, where the caller can answer, ask.
///
/// The ladder is the one issue #8 closed with: `yes` never buys a High, and
/// `allow_high` is sufficient on its own for one.
pub async fn confirm(
    risk: Risk,
    description: &str,
    yes: bool,
    allow_high: bool,
    approver: Option<&Approver>,
) -> Result<(), Blocked> {
    confirm_with_prefixes(risk, None, description, yes, allow_high, &[], approver).await
}

/// Like [`confirm`], but also honors the named prefix pre-approval tier: when
/// `command` is supplied (callers must omit it for actions recovered from model
/// reasoning) and strictly matches `allow_prefixes`, the command proceeds
/// without requiring the blanket `yes` or `allow_high` switches.
pub async fn confirm_with_prefixes(
    risk: Risk,
    command: Option<&str>,
    description: &str,
    yes: bool,
    allow_high: bool,
    allow_prefixes: &[String],
    approver: Option<&Approver>,
) -> Result<(), Blocked> {
    if risk >= Risk::Medium
        && command.is_some_and(|cmd| command_matches_prefix(cmd, allow_prefixes))
    {
        return Ok(());
    }
    if risk == Risk::High {
        if allow_high {
            return Ok(());
        }
        if let Some(approve) = approver {
            if approve(risk, description.to_string()).await {
                return Ok(());
            }
            return Err(Blocked(format!(
                "high-risk action declined by client: {description}"
            )));
        }
        return Err(Blocked(format!(
            "high-risk action blocked: {description}. Re-run with --allow-high / allow_high=true if intended"
        )));
    }
    if risk < Risk::Medium || yes {
        return Ok(());
    }
    // Medium without `yes`: ask through whatever channel the caller has. A client
    // that can answer an elicitation should get one, not an error that teaches it to
    // send `yes: true` next time -- which is how a gate gets trained out of existence.
    if let Some(approve) = approver {
        return if approve(risk, description.to_string()).await {
            Ok(())
        } else {
            Err(Blocked(format!(
                "{} risk action declined by client: {description}",
                risk.as_str()
            )))
        };
    }
    if !std::io::stdin().is_terminal() {
        return Err(Blocked(format!(
            "{} risk action requires --yes / yes=true, or a client that can answer confirmations: {description}",
            risk.as_str()
        )));
    }
    print!(
        "about to run a {} risk action: {}\nconfirm? [y/N] ",
        risk.as_str(),
        description
    );
    std::io::stdout()
        .flush()
        .map_err(|e| Blocked(format!("cannot prompt for confirmation: {e}")))?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| Blocked(format!("cannot read the answer: {e}")))?;
    if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(Blocked(format!(
            "{} risk action declined by the user: {description}",
            risk.as_str()
        )))
    }
}

impl Risk {
    /// One tier up, capped at High.
    ///
    /// Used for an action recovered from the model's reasoning rather than its
    /// content: a chain of thought contains hypotheticals and negations, so the same
    /// action stated there is not safer -- and "one tier up, ceiling at the top" is
    /// the whole of what we can honestly say about it.
    pub fn escalate(self) -> Risk {
        match self {
            Risk::None => Risk::Safe,
            Risk::Safe => Risk::Low,
            Risk::Low => Risk::Medium,
            Risk::Medium => Risk::High,
            Risk::High => Risk::High,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn approver(answer: bool) -> Approver {
        Arc::new(move |_, _| Box::pin(async move { answer }))
    }

    #[test]
    fn escalating_moves_one_tier_and_stops_at_the_top() {
        assert_eq!(Risk::Low.escalate(), Risk::Medium);
        assert_eq!(Risk::Medium.escalate(), Risk::High);
        assert_eq!(Risk::High.escalate(), Risk::High, "capped, not wrapped");
        assert_eq!(Risk::Safe.escalate(), Risk::Low);
    }

    #[tokio::test]
    async fn a_low_risk_action_needs_no_decision() {
        assert!(confirm(Risk::Low, "click a button", false, false, None)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn yes_does_not_buy_a_high_risk_action() {
        let blocked = confirm(Risk::High, "eval arbitrary script", true, false, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            blocked.contains("allow-high") || blocked.contains("allow_high"),
            "the message has to name the switch that actually allows it: {blocked}"
        );
    }

    #[tokio::test]
    async fn allow_high_alone_is_sufficient() {
        assert!(
            confirm(Risk::High, "eval arbitrary script", false, true, None)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_declined_confirmation_is_a_refusal_not_a_pass() {
        let outcome = confirm(
            Risk::Medium,
            "press Enter",
            false,
            false,
            Some(&approver(false)),
        )
        .await;
        assert!(outcome.is_err(), "the client said no, so the action stops");
        assert!(outcome.unwrap_err().to_string().contains("declined"));
        assert!(confirm(
            Risk::Medium,
            "press Enter",
            false,
            false,
            Some(&approver(true))
        )
        .await
        .is_ok());
    }

    #[test]
    fn the_approver_is_told_both_the_tier_and_what_is_about_to_happen() {
        // A hook that only receives a description cannot word its prompt for the
        // tier it is guarding, which is how "approve this?" becomes an Enter key.
        let seen = Arc::new(std::sync::Mutex::new(Vec::<(Risk, String)>::new()));
        let recorder = seen.clone();
        let hook: Approver = Arc::new(move |risk, description| {
            let recorder = recorder.clone();
            Box::pin(async move {
                recorder.lock().unwrap().push((risk, description));
                true
            })
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(confirm(
            Risk::Medium,
            "navigate across sites",
            false,
            false,
            Some(&hook),
        ))
        .unwrap();
        let asked = seen.lock().unwrap().clone();
        assert_eq!(
            asked,
            vec![(Risk::Medium, "navigate across sites".to_string())]
        );
    }

    #[test]
    fn prefix_matching_requires_whole_tokens_and_rejects_shell_bypasses() {
        let prefixes = parse_allow_prefixes("cargo test, git status, sudo rm, bash, git;id");
        assert_eq!(prefixes, vec!["cargo test", "git status"]);

        assert!(command_matches_prefix("cargo test", &prefixes));
        assert!(command_matches_prefix(
            "Cargo   test --workspace",
            &prefixes
        ));
        assert!(command_matches_prefix("git status --short", &prefixes));

        // Token boundary and prefix mismatch
        assert!(!command_matches_prefix("git status-evil", &prefixes));
        assert!(!command_matches_prefix("git push", &prefixes));
        // Shell chaining / redirection / substitution / control bytes
        assert!(!command_matches_prefix("git status && rm -rf /", &prefixes));
        assert!(!command_matches_prefix("git status; id", &prefixes));
        assert!(!command_matches_prefix("git status | sh", &prefixes));
        assert!(!command_matches_prefix("git status > /tmp/out", &prefixes));
        assert!(!command_matches_prefix("cargo test $(whoami)", &prefixes));
        assert!(!command_matches_prefix("cargo test `id`", &prefixes));
        assert!(!command_matches_prefix("cargo test\nrm -rf /", &prefixes));
        // Traversal and encoded/inline exec flags
        assert!(!command_matches_prefix("cargo test ../escape", &prefixes));
        assert!(!command_matches_prefix("cargo test -enc AAAA", &prefixes));
        assert!(!command_matches_prefix("cargo test -c foo", &prefixes));
        // Wrapper / interpreter heads can never match even if passed raw
        assert!(!command_matches_prefix("bash script.sh", &["bash".into()]));
        assert!(!command_matches_prefix("sudo git status", &prefixes));
    }

    #[tokio::test]
    async fn confirm_with_prefixes_approves_only_matching_commands() {
        let prefixes = parse_allow_prefixes("rm -rf ./target, cargo build");
        // Matching High-risk command proceeds without blunt allow_high.
        assert!(confirm_with_prefixes(
            Risk::High,
            Some("rm -rf ./target"),
            "run: rm -rf ./target",
            false,
            false,
            &prefixes,
            None,
        )
        .await
        .is_ok());
        // Non-matching High-risk command is still blocked.
        assert!(confirm_with_prefixes(
            Risk::High,
            Some("rm -rf /"),
            "run: rm -rf /",
            false,
            false,
            &prefixes,
            None,
        )
        .await
        .is_err());
        // Traversal attempt is blocked even though tokens start identically.
        assert!(confirm_with_prefixes(
            Risk::High,
            Some("rm -rf ./target/../important"),
            "run: rm -rf ./target/../important",
            false,
            false,
            &prefixes,
            None,
        )
        .await
        .is_err());
        // Reasoning-recovered commands omit `command: None` and never match.
        assert!(confirm_with_prefixes(
            Risk::High,
            None,
            "run (from reasoning): rm -rf ./target",
            false,
            false,
            &prefixes,
            None,
        )
        .await
        .is_err());
        // Matching Medium-risk command proceeds without yes.
        assert!(confirm_with_prefixes(
            Risk::Medium,
            Some("cargo build --release"),
            "run: cargo build --release",
            false,
            false,
            &prefixes,
            None,
        )
        .await
        .is_ok());
    }
}
