//! URL safety gate, compact accessibility tree formatting, shadow-DOM visibility
//! scripts, and ring-buffered CDP Runtime/Network telemetry capture.

use std::collections::{HashMap, VecDeque};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum URL length retained in network telemetry records.
pub const MAX_TELEMETRY_URL_CHARS: usize = 255;

/// Number of top-level navigations retained in the console/network ring buffer.
pub const MAX_TELEMETRY_NAVIGATIONS: usize = 3;

/// Maximum buffered console or network records across active buckets.
pub const MAX_TELEMETRY_ENTRIES: usize = 200;

/// HTTP header names whose values are always redacted from telemetry output.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-csrf-token",
];

/// Optional domain allowlist and HTTPS-only policy for browser navigation.
///
/// Configured via environment variables:
/// - `CUA_HUB_BROWSER_ALLOW_DOMAINS`: comma-separated exact hosts (`example.com`) or
///   subdomain wildcards (`*.example.com`). Parsed strictly via `reqwest::Url::host_str()`
///   (never raw string prefix matching) and re-checked after redirects.
/// - `CUA_HUB_BROWSER_ENFORCE_HTTPS`: when `1`/`true`/`yes`, rejects plain `http://`
///   and other non-HTTPS schemes (except `about:blank`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserUrlPolicy {
    pub allow_domains: Vec<String>,
    pub enforce_https: bool,
}

impl BrowserUrlPolicy {
    pub fn from_env() -> Self {
        let allow_domains = std::env::var("CUA_HUB_BROWSER_ALLOW_DOMAINS")
            .ok()
            .map(|raw| Self::parse_domains(&raw))
            .unwrap_or_default();
        let enforce_https = matches!(
            std::env::var("CUA_HUB_BROWSER_ENFORCE_HTTPS")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes"
        );
        Self {
            allow_domains,
            enforce_https,
        }
    }

    pub fn parse_domains(raw: &str) -> Vec<String> {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn is_active(&self) -> bool {
        self.enforce_https || !self.allow_domains.is_empty()
    }

    pub fn host_allowed(&self, host: &str) -> bool {
        if self.allow_domains.is_empty() {
            return true;
        }
        let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() {
            return false;
        }
        self.allow_domains.iter().any(|rule| {
            if let Some(suffix) = rule.strip_prefix("*.") {
                !suffix.is_empty()
                    && (clean == suffix
                        || (clean.len() > suffix.len()
                            && clean.ends_with(suffix)
                            && clean.as_bytes()[clean.len() - suffix.len() - 1] == b'.'))
            } else {
                clean == *rule
            }
        })
    }
}

/// Validate a URL before navigating or opening a browser tab using the active
/// environment [`BrowserUrlPolicy`].
///
/// By default only `http://`, `https://`, and `about:blank` are allowed.
/// `file://`, `chrome://`, and `data:` require `allow_unsafe_schemes = true`;
/// `javascript:` is always rejected.
pub fn validate_browser_url(url: &str, allow_unsafe_schemes: bool) -> Result<()> {
    validate_browser_url_with_policy(url, allow_unsafe_schemes, &BrowserUrlPolicy::from_env())
}

/// Validate a URL against scheme rules and an explicit [`BrowserUrlPolicy`].
pub fn validate_browser_url_with_policy(
    url: &str,
    allow_unsafe_schemes: bool,
    policy: &BrowserUrlPolicy,
) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        bail!("URL must not be empty");
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }
    let Some((scheme_raw, rest)) = trimmed.split_once(':') else {
        bail!("URL must include an http://, https://, or about:blank scheme: {trimmed}");
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" => {
            if !rest.starts_with("//") {
                bail!("malformed {scheme} URL (missing '//'): {trimmed}");
            }
            let parsed = reqwest::Url::parse(trimmed)
                .map_err(|e| anyhow!("malformed {scheme} URL `{trimmed}`: {e}"))?;
            let host = parsed
                .host_str()
                .filter(|h| !h.is_empty())
                .ok_or_else(|| anyhow!("{scheme} URL is missing host: {trimmed}"))?;
            if policy.enforce_https && parsed.scheme() != "https" {
                bail!(
                    "blocked non-HTTPS URL `{trimmed}`: CUA_HUB_BROWSER_ENFORCE_HTTPS is enabled"
                );
            }
            if !policy.host_allowed(host) {
                bail!("blocked URL host `{host}`: not in CUA_HUB_BROWSER_ALLOW_DOMAINS allowlist");
            }
            Ok(())
        }
        "javascript" => {
            bail!("refusing unsafe `javascript:` URL navigation; use eval only when explicitly permitted")
        }
        "file" | "chrome" | "data" => {
            if policy.enforce_https {
                bail!("blocked `{scheme}:` URL while CUA_HUB_BROWSER_ENFORCE_HTTPS is enabled");
            }
            if allow_unsafe_schemes {
                Ok(())
            } else {
                bail!(
                    "scheme `{scheme}:` is disabled by default; set allow_unsafe_schemes=true (--allow-unsafe-schemes) to permit it"
                )
            }
        }
        other => {
            if policy.enforce_https {
                bail!("blocked `{other}:` URL while CUA_HUB_BROWSER_ENFORCE_HTTPS is enabled");
            }
            if allow_unsafe_schemes && !other.is_empty() {
                Ok(())
            } else {
                bail!("unsupported or unsafe URL scheme `{other}:` in {trimmed}")
            }
        }
    }
}

/// Parse Chrome/Edge's `DevToolsActivePort` contents into `(port, ws_path)`.
pub fn parse_devtools_active_port_contents(contents: &str) -> Result<(u16, String)> {
    let mut lines = contents.lines().map(str::trim).filter(|l| !l.is_empty());
    let port_str = lines
        .next()
        .ok_or_else(|| anyhow!("DevToolsActivePort missing line 1 (port)"))?;
    let port: u16 = port_str
        .parse()
        .map_err(|e| anyhow!("invalid port `{port_str}` in DevToolsActivePort: {e}"))?;
    if port == 0 {
        bail!("DevToolsActivePort specified port 0");
    }
    let path = lines
        .next()
        .ok_or_else(|| anyhow!("DevToolsActivePort missing line 2 (WebSocket path)"))?;
    if !path.starts_with('/') {
        bail!("DevToolsActivePort line 2 must be a WebSocket path starting with `/`, got `{path}`");
    }
    Ok((port, path.to_string()))
}

/// JavaScript snippet checking visibility of a DOM element (`el`) including open shadow roots,
/// opacity/visibility, bounding box, and cursor/hidden-file-input heuristics.
pub const VISIBLE_JS: &str = r#"(el) => {
    if (!el || el.nodeType !== 1) return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') {
        return false;
    }
    const opacity = parseFloat(style.opacity);
    const isHiddenFileOrChoice =
        el.tagName === 'INPUT' &&
        (el.type === 'file' || el.type === 'checkbox' || el.type === 'radio') &&
        (el.labels && el.labels.length > 0);
    if (opacity <= 0.05 && !isHiddenFileOrChoice) {
        return false;
    }
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
        return isHiddenFileOrChoice;
    }
    const vw = window.innerWidth || document.documentElement.clientWidth || 0;
    const vh = window.innerHeight || document.documentElement.clientHeight || 0;
    return rect.bottom > 0 && rect.right > 0 && rect.left < vw && rect.top < vh;
}"#;

/// JavaScript snippet reporting top-most hit-test blocker info at viewport `(x, y)`,
/// piercing open shadow roots to identify the true obstructing control.
pub const BLOCKER_AT_JS: &str = r#"(x, y) => {
    let hit = document.elementFromPoint(x, y);
    while (hit && hit.shadowRoot && hit.shadowRoot.elementFromPoint) {
        const inner = hit.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === hit) break;
        hit = inner;
    }
    if (!hit) return null;
    const st = window.getComputedStyle(hit);
    const rect = hit.getBoundingClientRect();
    return {
        tag: hit.tagName,
        id: hit.id || null,
        class_name: typeof hit.className === 'string' ? hit.className : null,
        position: st ? st.position : null,
        cursor: st ? st.cursor : null,
        rect: { x: rect.left, y: rect.top, w: rect.width, h: rect.height }
    };
}"#;

/// Shared deep DOM element lookup expression (piercing open `shadowRoot` and same-origin `iframe`s).
pub const FIND_ELEMENT_DEEP_JS: &str = r#"((root) => {
    const walkRoots = (r, visitor) => {
        if (!r) return null;
        const direct = visitor(r);
        if (direct) return direct;
        let nodes = [];
        try { nodes = r.querySelectorAll('*'); } catch (e) {}
        for (const el of nodes) {
            if (el.shadowRoot) {
                const hit = walkRoots(el.shadowRoot, visitor);
                if (hit) return hit;
            }
            if (el.tagName === 'IFRAME') {
                try {
                    if (el.contentDocument) {
                        const hit = walkRoots(el.contentDocument, visitor);
                        if (hit) return hit;
                    }
                } catch (e) {}
            }
        }
        return null;
    };
    const collect = (r, out) => {
        if (!r) return out;
        try {
            out.push(...r.querySelectorAll('a,button,input,textarea,select,[role=button],[role=link],[role=textbox],li,label,[tabindex]'));
        } catch (err) {}
        try {
            for (const el of r.querySelectorAll('*')) {
                if (el.shadowRoot) collect(el.shadowRoot, out);
                if (el.tagName === 'IFRAME') {
                    try {
                        if (el.contentDocument) collect(el.contentDocument, out);
                    } catch (err) {}
                }
            }
        } catch (err) {}
        return out;
    };
    if (raw.startsWith('text=')) {
        const needle = raw.slice(5).toLowerCase();
        const isCursorInteractive = (e) => {
            if (!e || e.nodeType !== 1) return false;
            try {
                const st = window.getComputedStyle(e);
                return st && st.cursor === 'pointer';
            } catch (err) { return false; }
        };
        const pool = collect(document, []);
        return pool.find(e => ((e.innerText || e.value || e.getAttribute('aria-label') || e.getAttribute('placeholder') || '').toLowerCase().includes(needle)))
            || collect(document, []).find(e => isCursorInteractive(e) && (e.innerText || '').toLowerCase().includes(needle))
            || null;
    }
    return walkRoots(root || document, (r) => {
        try { return r.querySelector(raw); } catch (err) { return null; }
    });
})(document)"#;

/// Compact accessibility node candidate with a stable `<frame>-<backendNodeId>` ref.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AxCandidate {
    pub ref_id: String,
    pub frame_prefix: String,
    pub backend_node_id: i64,
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

const INTERACTIVE_OR_LANDMARK_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "switch",
    "slider",
    "spinbutton",
    "option",
    "heading",
    "StaticText",
];

/// Truncate text safely at UTF-8 char boundaries.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn extract_ax_prop(node: &Value, prop_name: &str) -> Option<String> {
    node.get("properties")?
        .as_array()?
        .iter()
        .find(|p| p["name"].as_str() == Some(prop_name))
        .and_then(|p| p["value"]["value"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Restrict a flat CDP `Accessibility.getFullAXTree` node slice to the subtree rooted
/// at `root_backend_node_id` (DFS order using each node's `childIds`).
pub fn filter_ax_subtree(nodes: &[Value], root_backend_node_id: i64) -> Vec<Value> {
    let mut by_node_id: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
    let mut root_idx: Option<usize> = None;
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(nid) = node["nodeId"].as_str() {
            by_node_id.insert(nid, idx);
        }
        if root_idx.is_none() && node["backendDOMNodeId"].as_i64() == Some(root_backend_node_id) {
            root_idx = Some(idx);
        }
    }
    let Some(start) = root_idx else {
        return Vec::new();
    };
    let mut visited = vec![false; nodes.len()];
    let mut stack = vec![start];
    let mut out = Vec::new();
    while let Some(idx) = stack.pop() {
        if visited[idx] {
            continue;
        }
        visited[idx] = true;
        let node = &nodes[idx];
        out.push(node.clone());
        if let Some(children) = node["childIds"].as_array() {
            for cid in children.iter().rev() {
                if let Some(cid_str) = cid.as_str() {
                    if let Some(&child_idx) = by_node_id.get(cid_str) {
                        if !visited[child_idx] {
                            stack.push(child_idx);
                        }
                    }
                }
            }
        }
    }
    out
}

fn ax_matches_query(
    query_tokens: &[String],
    ref_id: &str,
    role: &str,
    name: &str,
    value: Option<&str>,
) -> bool {
    if query_tokens.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {}",
        ref_id.to_ascii_lowercase(),
        role.to_ascii_lowercase(),
        name.to_ascii_lowercase(),
        value.unwrap_or("").to_ascii_lowercase()
    );
    query_tokens.iter().all(|tok| hay.contains(tok.as_str()))
}

/// Convert raw CDP `Accessibility.getFullAXTree` `nodes` into compact [`AxCandidate`] entries
/// and prompt text:
/// - Prunes `generic` / `none` / `InlineTextBox` / ignored noise.
/// - Aggregates consecutive `StaticText` nodes into single lines.
/// - Assigns deterministic `<frame_prefix>-<backendNodeId>` refs when `backendDOMNodeId` exists.
pub fn format_ax_candidates(
    nodes: &[Value],
    frame_prefix: &str,
    max_lines: usize,
    max_bytes: usize,
) -> (Vec<AxCandidate>, String) {
    format_ax_candidates_scoped(nodes, frame_prefix, max_lines, max_bytes, None, None)
}

/// Like [`format_ax_candidates`], with optional subtree scoping (`root_backend_node_id`)
/// and case-insensitive multi-token semantic filtering (`query`).
pub fn format_ax_candidates_scoped(
    nodes: &[Value],
    frame_prefix: &str,
    max_lines: usize,
    max_bytes: usize,
    root_backend_node_id: Option<i64>,
    query: Option<&str>,
) -> (Vec<AxCandidate>, String) {
    let scoped_storage;
    let slice: &[Value] = if let Some(root_bid) = root_backend_node_id {
        scoped_storage = filter_ax_subtree(nodes, root_bid);
        &scoped_storage
    } else {
        nodes
    };
    let query_tokens: Vec<String> = query
        .map(|q| {
            q.split_whitespace()
                .map(|t| t.to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut candidates = Vec::new();
    let mut out = String::new();
    let mut pending_text: Option<(String, Option<i64>)> = None;

    let flush_text = |pending: &mut Option<(String, Option<i64>)>,
                      candidates: &mut Vec<AxCandidate>,
                      out: &mut String|
     -> bool {
        let Some((text, bid)) = pending.take() else {
            return true;
        };
        let compact = cua_core::security::sanitize_untrusted_line(&text);
        if compact.is_empty() {
            return true;
        }
        let clipped = truncate_chars(&compact, 140);
        let ref_id = bid
            .map(|id| format!("{frame_prefix}-{id}"))
            .unwrap_or_else(|| format!("{frame_prefix}-text"));
        if !ax_matches_query(&query_tokens, &ref_id, "text", &clipped, None) {
            return true;
        }
        let line = format!("[{ref_id}] text: {clipped}\n");
        if out.len() + line.len() > max_bytes || candidates.len() >= max_lines {
            return false;
        }
        out.push_str(&line);
        candidates.push(AxCandidate {
            ref_id,
            frame_prefix: frame_prefix.to_string(),
            backend_node_id: bid.unwrap_or(0),
            role: "text".to_string(),
            name: clipped,
            value: None,
        });
        true
    };

    for node in slice {
        if node["ignored"].as_bool().unwrap_or(true) {
            continue;
        }
        let role = node["role"]["value"].as_str().unwrap_or_default().trim();
        if role.is_empty() || matches!(role, "generic" | "none" | "InlineTextBox" | "LineBreak") {
            continue;
        }
        let name = cua_core::security::sanitize_untrusted_line(
            node["name"]["value"].as_str().unwrap_or_default(),
        );
        let value = node["value"]["value"]
            .as_str()
            .map(cua_core::security::sanitize_untrusted_line)
            .filter(|s| !s.is_empty());
        let bid = node["backendDOMNodeId"].as_i64();

        if role == "StaticText" {
            if name.is_empty() {
                continue;
            }
            if !query_tokens.is_empty() {
                // Chrome emits getFullAXTree in BFS level order, so consecutive StaticText
                // nodes often belong to unrelated buttons/sections. Keep them separate in
                // query mode and skip child text already represented by an emitted control.
                let already_covered = candidates
                    .iter()
                    .any(|c: &AxCandidate| c.role != "text" && c.name.eq_ignore_ascii_case(&name));
                if !already_covered {
                    pending_text = Some((name, bid));
                    if !flush_text(&mut pending_text, &mut candidates, &mut out) {
                        return (candidates, out);
                    }
                }
                continue;
            }
            match &mut pending_text {
                Some((buf, _)) if buf.len() + name.len() < 140 => {
                    if !buf.is_empty() {
                        buf.push(' ');
                    }
                    buf.push_str(&name);
                }
                _ => {
                    if !flush_text(&mut pending_text, &mut candidates, &mut out) {
                        return (candidates, out);
                    }
                    pending_text = Some((name, bid));
                }
            }
            continue;
        }

        if !flush_text(&mut pending_text, &mut candidates, &mut out) {
            return (candidates, out);
        }

        let is_kept_role =
            INTERACTIVE_OR_LANDMARK_ROLES.contains(&role) || !name.is_empty() || value.is_some();
        if !is_kept_role || (name.is_empty() && value.is_none()) {
            continue;
        }

        let Some(node_id) = bid else {
            // Non-text controls without a backendDOMNodeId have no actionable DOM target;
            // still surface headings if named cleanly.
            if role == "heading"
                && !name.is_empty()
                && ax_matches_query(&query_tokens, "", role, &name, value.as_deref())
            {
                let line = format!("- heading: {}\n", truncate_chars(&name, 120));
                if out.len() + line.len() > max_bytes || candidates.len() >= max_lines {
                    return (candidates, out);
                }
                out.push_str(&line);
            }
            continue;
        };

        let ref_id = format!("{frame_prefix}-{node_id}");
        if !ax_matches_query(&query_tokens, &ref_id, role, &name, value.as_deref()) {
            continue;
        }
        let mut details = String::new();
        if !name.is_empty() {
            details.push_str(&format!(" \"{}\"", truncate_chars(&name, 100)));
        }
        if let Some(v) = &value {
            details.push_str(&format!(" val=\"{}\"", truncate_chars(v, 60)));
        }
        if let Some(checked) = extract_ax_prop(node, "checked") {
            details.push_str(&format!(" checked={checked}"));
        }
        let line = format!("[{ref_id}] {role}{details}\n");
        if out.len() + line.len() > max_bytes || candidates.len() >= max_lines {
            return (candidates, out);
        }
        out.push_str(&line);
        candidates.push(AxCandidate {
            ref_id,
            frame_prefix: frame_prefix.to_string(),
            backend_node_id: node_id,
            role: role.to_string(),
            name: truncate_chars(&name, 100),
            value,
        });
    }

    let _ = flush_text(&mut pending_text, &mut candidates, &mut out);
    (candidates, out)
}

/// Redact sensitive HTTP header values while preserving safe header names and values.
pub fn redact_headers(headers: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(headers.len());
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        let val = if SENSITIVE_HEADERS.contains(&lower.as_str()) {
            "[REDACTED]".to_string()
        } else {
            truncate_chars(v.as_str().unwrap_or(&v.to_string()), 160)
        };
        out.push((k.clone(), val));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// A recorded browser console log or uncaught runtime exception.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub nav_epoch: u64,
    pub level: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    pub repeat_count: u32,
}

/// A recorded HTTP request/response summary from CDP `Network.*` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkEntry {
    pub nav_epoch: u64,
    pub request_id: String,
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_headers: Vec<(String, String)>,
}

/// Non-consuming side-channel state change observed during a browser action
/// (unexpected JS modal dialog, newly spawned tab/popup, or file download).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserStateChange {
    DialogDismissed {
        dialog_type: String,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    TabOpened {
        target_id: String,
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    DownloadStarted {
        filename: String,
        url: String,
    },
}

const MAX_STATE_CHANGES: usize = 32;

/// Bounded ring buffer holding CDP Runtime/Network/Page events across the last
/// [`MAX_TELEMETRY_NAVIGATIONS`] top-level navigations.
#[derive(Debug, Default)]
pub struct EventBuffer {
    nav_epoch: u64,
    console: VecDeque<ConsoleEntry>,
    network: VecDeque<NetworkEntry>,
    network_index: HashMap<String, usize>,
    state_changes: VecDeque<BrowserStateChange>,
    self_target_id: Option<String>,
    track_new_tabs: bool,
    pending_dialog_dismiss: bool,
}

impl EventBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_self_target_id(&mut self, target_id: impl Into<String>) {
        self.self_target_id = Some(target_id.into());
    }

    /// Enable recording `Target.targetCreated` as `TabOpened` once initial
    /// target discovery completes.
    pub fn enable_tab_change_tracking(&mut self) {
        self.track_new_tabs = true;
    }

    pub fn record_state_change(&mut self, change: BrowserStateChange) {
        if self.state_changes.len() >= MAX_STATE_CHANGES {
            self.state_changes.pop_front();
        }
        self.state_changes.push_back(change);
    }

    pub fn take_state_changes(&mut self) -> Vec<BrowserStateChange> {
        self.state_changes.drain(..).collect()
    }

    pub fn take_pending_dialog_dismiss(&mut self) -> bool {
        std::mem::take(&mut self.pending_dialog_dismiss)
    }

    /// Advance top-level navigation epoch and evict events older than the last
    /// [`MAX_TELEMETRY_NAVIGATIONS`] navigations.
    pub fn advance_navigation(&mut self) {
        self.nav_epoch = self.nav_epoch.saturating_add(1);
        let min_epoch = self
            .nav_epoch
            .saturating_sub((MAX_TELEMETRY_NAVIGATIONS as u64).saturating_sub(1));
        while self
            .console
            .front()
            .is_some_and(|e| e.nav_epoch < min_epoch)
        {
            self.console.pop_front();
        }
        let mut evicted = false;
        while self
            .network
            .front()
            .is_some_and(|e| e.nav_epoch < min_epoch)
        {
            self.network.pop_front();
            evicted = true;
        }
        if evicted {
            self.rebuild_network_index();
        }
    }

    fn rebuild_network_index(&mut self) {
        self.network_index.clear();
        for (i, entry) in self.network.iter().enumerate() {
            self.network_index.insert(entry.request_id.clone(), i);
        }
    }

    /// Record a console entry, coalescing consecutive identical entries via `repeat_count`.
    pub fn record_console(
        &mut self,
        level: impl Into<String>,
        text: impl Into<String>,
        url: Option<String>,
        line: Option<u64>,
    ) {
        let level = level.into();
        let text = truncate_chars(&text.into(), 500);
        let url = url.map(|u| truncate_chars(&u, MAX_TELEMETRY_URL_CHARS));
        if let Some(last) = self.console.back_mut() {
            if last.nav_epoch == self.nav_epoch
                && last.level == level
                && last.text == text
                && last.url == url
                && last.line == line
            {
                last.repeat_count = last.repeat_count.saturating_add(1);
                return;
            }
        }
        if self.console.len() >= MAX_TELEMETRY_ENTRIES {
            self.console.pop_front();
        }
        self.console.push_back(ConsoleEntry {
            nav_epoch: self.nav_epoch,
            level,
            text,
            url,
            line,
            repeat_count: 1,
        });
    }

    /// Record a `Network.requestWillBeSent` event with URL truncation & header redaction.
    pub fn record_network_request(
        &mut self,
        request_id: String,
        method: String,
        url: &str,
        resource_type: Option<String>,
        headers: Option<&serde_json::Map<String, Value>>,
    ) {
        if self.network.len() >= MAX_TELEMETRY_ENTRIES {
            self.network.pop_front();
            self.rebuild_network_index();
        }
        let idx = self.network.len();
        self.network.push_back(NetworkEntry {
            nav_epoch: self.nav_epoch,
            request_id: request_id.clone(),
            method,
            url: truncate_chars(url, MAX_TELEMETRY_URL_CHARS),
            status: None,
            resource_type,
            failed_error: None,
            request_headers: headers.map(redact_headers).unwrap_or_default(),
        });
        self.network_index.insert(request_id, idx);
    }

    /// Update status code from `Network.responseReceived`.
    pub fn record_network_response(&mut self, request_id: &str, status: u16) {
        if let Some(&idx) = self.network_index.get(request_id) {
            if let Some(entry) = self.network.get_mut(idx) {
                entry.status = Some(status);
            }
        }
    }

    /// Record network failure text from `Network.loadingFailed`.
    pub fn record_network_failed(&mut self, request_id: &str, error_text: String) {
        if let Some(&idx) = self.network_index.get(request_id) {
            if let Some(entry) = self.network.get_mut(idx) {
                entry.failed_error = Some(truncate_chars(&error_text, 200));
            }
        }
    }

    /// Ingest a raw CDP event JSON object (`{ "method": ..., "params": ... }`).
    /// Returns `Some((session_id, target_id))` if a new OOPIF target attached via `Target.attachedToTarget`.
    pub fn ingest_cdp_event(&mut self, event: &Value) -> Option<(String, String)> {
        let method = event["method"].as_str()?;
        let params = &event["params"];
        match method {
            "Page.frameNavigated" => {
                if params["frame"].get("parentId").is_none()
                    || params["frame"]["parentId"].is_null()
                {
                    self.advance_navigation();
                }
            }
            "Runtime.consoleAPICalled" => {
                let level = params["type"].as_str().unwrap_or("log").to_string();
                let text = params["args"]
                    .as_array()
                    .map(|args| {
                        args.iter()
                            .map(|a| {
                                a["value"]
                                    .as_str()
                                    .map(str::to_string)
                                    .or_else(|| a["description"].as_str().map(str::to_string))
                                    .unwrap_or_else(|| a["value"].to_string())
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let top_frame = &params["stackTrace"]["callFrames"][0];
                let url = top_frame["url"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let line = top_frame["lineNumber"].as_u64();
                self.record_console(level, text, url, line);
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let msg = details["exception"]["description"]
                    .as_str()
                    .or_else(|| details["text"].as_str())
                    .unwrap_or("uncaught exception")
                    .to_string();
                let url = details["url"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let line = details["lineNumber"].as_u64();
                self.record_console("error", msg, url, line);
            }
            "Log.entryAdded" => {
                let entry = &params["entry"];
                let level = entry["level"].as_str().unwrap_or("info").to_string();
                let text = entry["text"].as_str().unwrap_or_default().to_string();
                let url = entry["url"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let line = entry["lineNumber"].as_u64();
                self.record_console(level, text, url, line);
            }
            "Network.requestWillBeSent" => {
                let req_id = params["requestId"].as_str().unwrap_or_default().to_string();
                let method_str = params["request"]["method"]
                    .as_str()
                    .unwrap_or("GET")
                    .to_string();
                let url = params["request"]["url"].as_str().unwrap_or_default();
                let rtype = params["type"].as_str().map(str::to_string);
                let headers = params["request"]["headers"].as_object();
                if !req_id.is_empty() && !url.is_empty() {
                    self.record_network_request(req_id, method_str, url, rtype, headers);
                }
            }
            "Network.responseReceived" => {
                if let Some(req_id) = params["requestId"].as_str() {
                    if let Some(status) = params["response"]["status"].as_u64() {
                        self.record_network_response(req_id, status.min(u16::MAX as u64) as u16);
                    }
                }
            }
            "Network.loadingFailed" => {
                if let Some(req_id) = params["requestId"].as_str() {
                    let err = params["errorText"]
                        .as_str()
                        .unwrap_or("loading failed")
                        .to_string();
                    self.record_network_failed(req_id, err);
                }
            }
            "Page.javascriptDialogOpening" => {
                let dialog_type = cua_core::security::sanitize_untrusted_line(
                    params["type"].as_str().unwrap_or("alert"),
                );
                let message = truncate_chars(
                    &cua_core::security::sanitize_untrusted_line(
                        params["message"].as_str().unwrap_or_default(),
                    ),
                    240,
                );
                let url = params["url"]
                    .as_str()
                    .map(cua_core::security::sanitize_untrusted_line)
                    .filter(|s| !s.is_empty())
                    .map(|u| truncate_chars(&u, MAX_TELEMETRY_URL_CHARS));
                self.pending_dialog_dismiss = true;
                self.record_state_change(BrowserStateChange::DialogDismissed {
                    dialog_type,
                    message,
                    url,
                });
            }
            "Page.windowOpen" => {
                let url = truncate_chars(
                    &cua_core::security::sanitize_untrusted_line(
                        params["url"].as_str().unwrap_or_default(),
                    ),
                    MAX_TELEMETRY_URL_CHARS,
                );
                let title = params["windowName"]
                    .as_str()
                    .map(cua_core::security::sanitize_untrusted_line)
                    .filter(|s| !s.is_empty())
                    .map(|t| truncate_chars(&t, 120));
                self.record_state_change(BrowserStateChange::TabOpened {
                    target_id: String::new(),
                    url,
                    title,
                });
            }
            "Target.targetCreated" => {
                if self.track_new_tabs {
                    let info = &params["targetInfo"];
                    let kind = info["type"].as_str().unwrap_or_default();
                    let tid = info["targetId"].as_str().unwrap_or_default();
                    let is_self = self.self_target_id.as_deref() == Some(tid);
                    if kind == "page" && !tid.is_empty() && !is_self {
                        let url = truncate_chars(
                            &cua_core::security::sanitize_untrusted_line(
                                info["url"].as_str().unwrap_or_default(),
                            ),
                            MAX_TELEMETRY_URL_CHARS,
                        );
                        let title = info["title"]
                            .as_str()
                            .map(cua_core::security::sanitize_untrusted_line)
                            .filter(|s| !s.is_empty())
                            .map(|t| truncate_chars(&t, 120));
                        self.record_state_change(BrowserStateChange::TabOpened {
                            target_id: tid.to_string(),
                            url,
                            title,
                        });
                    }
                }
            }
            "Page.downloadWillBegin" | "Browser.downloadWillBegin" => {
                let filename = truncate_chars(
                    &cua_core::security::sanitize_untrusted_line(
                        params["suggestedFilename"].as_str().unwrap_or_default(),
                    ),
                    160,
                );
                let url = truncate_chars(
                    &cua_core::security::sanitize_untrusted_line(
                        params["url"].as_str().unwrap_or_default(),
                    ),
                    MAX_TELEMETRY_URL_CHARS,
                );
                self.record_state_change(BrowserStateChange::DownloadStarted { filename, url });
            }
            "Target.attachedToTarget" => {
                let sid = params["sessionId"].as_str()?;
                let tid = params["targetInfo"]["targetId"]
                    .as_str()
                    .unwrap_or_default();
                let kind = params["targetInfo"]["type"].as_str().unwrap_or_default();
                if !sid.is_empty() && matches!(kind, "iframe" | "page") {
                    return Some((sid.to_string(), tid.to_string()));
                }
            }
            _ => {}
        }
        None
    }

    /// Return up to `limit` most recent console entries.
    pub fn console_logs(&self, limit: usize) -> Vec<ConsoleEntry> {
        let n = self.console.len().min(limit.max(1));
        self.console
            .iter()
            .skip(self.console.len() - n)
            .cloned()
            .collect()
    }

    /// Return up to `limit` most recent network entries.
    pub fn network_logs(&self, limit: usize) -> Vec<NetworkEntry> {
        let n = self.network.len().min(limit.max(1));
        self.network
            .iter()
            .skip(self.network.len() - n)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn url_scheme_gate_allows_safe_and_blocks_unsafe_by_default() {
        assert!(validate_browser_url("https://example.com/path?a=1", false).is_ok());
        assert!(validate_browser_url("http://127.0.0.1:8080", false).is_ok());
        assert!(validate_browser_url("about:blank", false).is_ok());
        assert!(validate_browser_url("ABOUT:BLANK", false).is_ok());

        for unsafe_url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "chrome://settings",
            "data:text/html,hi",
            "ftp://example.com",
            "not-a-url",
            "",
        ] {
            assert!(
                validate_browser_url(unsafe_url, false).is_err(),
                "expected `{unsafe_url}` to be rejected by default"
            );
        }

        // Opt-in allows file/chrome/data, still rejects javascript:.
        assert!(validate_browser_url("file:///tmp/test.html", true).is_ok());
        assert!(validate_browser_url("data:text/plain,ok", true).is_ok());
        assert!(validate_browser_url("chrome://version", true).is_ok());
        assert!(validate_browser_url("javascript:alert(1)", true).is_err());
    }

    #[test]
    fn browser_url_policy_enforces_domains_https_and_rejects_userinfo_bypass() {
        let policy = BrowserUrlPolicy {
            allow_domains: BrowserUrlPolicy::parse_domains("example.com, *.corp.internal"),
            enforce_https: true,
        };
        assert!(validate_browser_url_with_policy("https://example.com/a", false, &policy).is_ok());
        assert!(
            validate_browser_url_with_policy("https://app.corp.internal/x", false, &policy).is_ok()
        );
        assert!(validate_browser_url_with_policy("https://corp.internal/", false, &policy).is_ok());
        assert!(validate_browser_url_with_policy("about:blank", false, &policy).is_ok());

        // Plain HTTP blocked when enforce_https = true.
        assert!(validate_browser_url_with_policy("http://example.com/a", false, &policy).is_err());
        // Subdomain suffix spoofing & userinfo host spoofing blocked via reqwest::Url host parsing.
        assert!(
            validate_browser_url_with_policy("https://evil-corp.internal/", false, &policy)
                .is_err()
        );
        assert!(
            validate_browser_url_with_policy("https://example.com@evil.org/", false, &policy)
                .is_err()
        );
        assert!(validate_browser_url_with_policy("https://evil.org/", false, &policy).is_err());
        assert!(validate_browser_url_with_policy("file:///etc/hosts", true, &policy).is_err());
    }

    #[test]
    fn parse_devtools_active_port_validates_port_and_path() {
        let (port, path) = parse_devtools_active_port_contents("9222\n/devtools/browser/abc-123\n")
            .expect("valid active port file");
        assert_eq!(port, 9222);
        assert_eq!(path, "/devtools/browser/abc-123");

        assert!(parse_devtools_active_port_contents("0\n/devtools/browser/x\n").is_err());
        assert!(parse_devtools_active_port_contents("9222\nrelative/path\n").is_err());
        assert!(parse_devtools_active_port_contents("abc\n/devtools/browser/x\n").is_err());
        assert!(parse_devtools_active_port_contents("9222\n").is_err());
    }

    #[test]
    fn format_ax_candidates_prunes_generic_merges_static_text_and_formats_refs() {
        let nodes = vec![
            json!({ "ignored": true, "role": { "value": "RootWebArea" } }),
            json!({ "ignored": false, "role": { "value": "generic" }, "name": { "value": "wrap" }, "backendDOMNodeId": 1 }),
            json!({ "ignored": false, "role": { "value": "StaticText" }, "name": { "value": "Hello" }, "backendDOMNodeId": 10 }),
            json!({ "ignored": false, "role": { "value": "StaticText" }, "name": { "value": "World" }, "backendDOMNodeId": 11 }),
            json!({
                "ignored": false,
                "role": { "value": "button" },
                "name": { "value": "Submit Order" },
                "backendDOMNodeId": 42
            }),
            json!({
                "ignored": false,
                "role": { "value": "checkbox" },
                "name": { "value": "Agree" },
                "properties": [{ "name": "checked", "value": { "value": "true" } }],
                "backendDOMNodeId": 43
            }),
        ];
        let (cands, text) = format_ax_candidates(&nodes, "f0", 50, 4000);
        assert!(!text.contains("generic"));
        assert!(text.contains("[f0-10] text: Hello World"), "got:\n{text}");
        assert!(
            text.contains("[f0-42] button \"Submit Order\""),
            "got:\n{text}"
        );
        assert!(
            text.contains("[f0-43] checkbox \"Agree\" checked=true"),
            "got:\n{text}"
        );
        assert_eq!(cands.len(), 3);
        assert_eq!(cands[1].ref_id, "f0-42");
        assert_eq!(cands[1].backend_node_id, 42);
    }

    #[test]
    fn event_buffer_dedups_console_redacts_headers_truncates_url_and_keeps_3_navs() {
        let mut buf = EventBuffer::new();
        buf.record_console(
            "error",
            "boom",
            Some("https://a.com/app.js".into()),
            Some(12),
        );
        buf.record_console(
            "error",
            "boom",
            Some("https://a.com/app.js".into()),
            Some(12),
        );
        buf.record_console("warn", "heads up", None, None);

        let logs = buf.console_logs(10);
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].repeat_count, 2);
        assert_eq!(logs[1].repeat_count, 1);

        let long_url = format!("https://example.com/{}", "x".repeat(300));
        let mut hdrs = serde_json::Map::new();
        hdrs.insert("Authorization".into(), json!("Bearer super-secret-token"));
        hdrs.insert("Cookie".into(), json!("session=abc"));
        hdrs.insert("Content-Type".into(), json!("application/json"));
        buf.record_network_request(
            "req-1".into(),
            "POST".into(),
            &long_url,
            Some("XHR".into()),
            Some(&hdrs),
        );
        buf.record_network_response("req-1", 401);

        let net = buf.network_logs(10);
        assert_eq!(net.len(), 1);
        assert!(net[0].url.chars().count() <= MAX_TELEMETRY_URL_CHARS + 1);
        assert_eq!(net[0].status, Some(401));
        assert!(net[0]
            .request_headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "[REDACTED]"));
        assert!(net[0]
            .request_headers
            .iter()
            .any(|(k, v)| k == "Cookie" && v == "[REDACTED]"));
        assert!(net[0]
            .request_headers
            .iter()
            .any(|(k, v)| k == "Content-Type" && v == "application/json"));

        // Advance through 3 new top-level navigations: epoch 0 entries must be evicted!
        buf.advance_navigation(); // epoch 1
        buf.record_console("info", "nav1", None, None);
        buf.advance_navigation(); // epoch 2
        buf.advance_navigation(); // epoch 3 -> keeps epochs 1, 2, 3 (evicts epoch 0)

        let kept = buf.console_logs(10);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "nav1");
        assert!(buf.network_logs(10).is_empty());
    }

    #[test]
    fn scoped_ax_candidates_filters_subtree_and_query_tokens() {
        let nodes = vec![
            json!({ "nodeId": "1", "ignored": false, "role": { "value": "RootWebArea" }, "childIds": ["2", "5"], "backendDOMNodeId": 100 }),
            json!({ "nodeId": "2", "ignored": false, "role": { "value": "form" }, "name": { "value": "Checkout Form" }, "childIds": ["3", "4"], "backendDOMNodeId": 200 }),
            json!({ "nodeId": "3", "ignored": false, "role": { "value": "textbox" }, "name": { "value": "Coupon Code" }, "backendDOMNodeId": 201 }),
            json!({ "nodeId": "4", "ignored": false, "role": { "value": "button" }, "name": { "value": "Submit Order" }, "backendDOMNodeId": 202 }),
            json!({ "nodeId": "5", "ignored": false, "role": { "value": "navigation" }, "name": { "value": "Footer Nav" }, "childIds": ["6"], "backendDOMNodeId": 300 }),
            json!({ "nodeId": "6", "ignored": false, "role": { "value": "link" }, "name": { "value": "Privacy Policy" }, "backendDOMNodeId": 301 }),
        ];

        // Subtree scoping to form (backendDOMNodeId = 200) excludes Footer Nav / Privacy Policy.
        let (sub_cands, sub_text) =
            format_ax_candidates_scoped(&nodes, "f0", 50, 4000, Some(200), None);
        assert!(
            sub_text.contains("[f0-201] textbox \"Coupon Code\""),
            "{sub_text}"
        );
        assert!(
            sub_text.contains("[f0-202] button \"Submit Order\""),
            "{sub_text}"
        );
        assert!(!sub_text.contains("Privacy Policy"), "{sub_text}");
        assert_eq!(sub_cands.len(), 3);

        // Multi-token semantic query matches across role + name.
        let (q_cands, q_text) =
            format_ax_candidates_scoped(&nodes, "f0", 50, 4000, None, Some("button order"));
        assert_eq!(q_cands.len(), 1);
        assert_eq!(q_cands[0].ref_id, "f0-202");
        assert!(
            q_text.contains("[f0-202] button \"Submit Order\""),
            "{q_text}"
        );
    }

    #[test]
    fn event_buffer_records_state_changes_and_ignores_initial_tabs() {
        let mut buf = EventBuffer::new();
        buf.set_self_target_id("tab-self");

        // Pre-existing tab discovered before enable_tab_change_tracking() is ignored.
        buf.ingest_cdp_event(&json!({
            "method": "Target.targetCreated",
            "params": { "targetInfo": { "targetId": "tab-old", "type": "page", "url": "https://old.test" } }
        }));
        assert!(buf.take_state_changes().is_empty());

        buf.enable_tab_change_tracking();
        // Self target is ignored; genuinely new popup tab is recorded.
        buf.ingest_cdp_event(&json!({
            "method": "Target.targetCreated",
            "params": { "targetInfo": { "targetId": "tab-self", "type": "page", "url": "https://self.test" } }
        }));
        buf.ingest_cdp_event(&json!({
            "method": "Target.targetCreated",
            "params": { "targetInfo": { "targetId": "tab-new", "type": "page", "url": "https://new.test", "title": "Popup\u{202E}" } }
        }));
        buf.ingest_cdp_event(&json!({
            "method": "Page.javascriptDialogOpening",
            "params": { "type": "confirm", "message": "Saved!\nOK", "url": "https://self.test" }
        }));
        buf.ingest_cdp_event(&json!({
            "method": "Page.downloadWillBegin",
            "params": { "suggestedFilename": "report.pdf", "url": "https://self.test/dl" }
        }));

        assert!(buf.take_pending_dialog_dismiss());
        assert!(!buf.take_pending_dialog_dismiss());

        let changes = buf.take_state_changes();
        assert_eq!(changes.len(), 3);
        assert_eq!(
            changes[0],
            BrowserStateChange::TabOpened {
                target_id: "tab-new".into(),
                url: "https://new.test".into(),
                title: Some("Popup".into()),
            }
        );
        assert_eq!(
            changes[1],
            BrowserStateChange::DialogDismissed {
                dialog_type: "confirm".into(),
                message: "Saved! OK".into(),
                url: Some("https://self.test".into()),
            }
        );
        assert_eq!(
            changes[2],
            BrowserStateChange::DownloadStarted {
                filename: "report.pdf".into(),
                url: "https://self.test/dl".into(),
            }
        );
        assert!(buf.take_state_changes().is_empty());
    }
}
