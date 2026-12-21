//! Accessibility-tree snapshots.
//!
//! Phase 2 ships the read side: a compact, text representation of the desktop
//! control tree that can be given to a model as context (hybrid grounding) or
//! printed for debugging. Invoking controls by name comes next.

pub mod atspi;
pub mod target;

use cua_core::Result;
use serde::{Deserialize, Serialize};

/// The `changed / unchanged / unverifiable` vocabulary lives in `cua_core::policy`
/// so that the desktop engines and the browser one report with one word list, not two.
pub use cua_core::policy::Effect;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiNode {
    /// Index assigned by the caller. `window_state` assigns indexes from a
    /// per-window registry keyed by [`UiNode::signature`], so the same control
    /// keeps the same number across observations until it disappears.
    #[serde(default)]
    pub index: usize,
    pub depth: usize,
    pub control_type: String,
    pub name: String,
    pub automation_id: String,
    pub rect: (i32, i32, i32, i32),
    /// Structural identity: the path of (ordinal, control type, automation id)
    /// from the window root to this node. Names and rectangles are deliberately
    /// excluded so that editing a caption does not renumber the control.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signature: String,
    /// Current text value, when the control exposes one and it differs from the
    /// name. Lets the model read a field without a second call.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// Secondary actions the control actually exposes. Never guess a name that
    /// is not listed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// True when this control owns keyboard focus.
    #[serde(default, skip_serializing_if = "is_false")]
    pub focused: bool,
    /// True when this control is currently selected (list items, tabs, rows).
    #[serde(default, skip_serializing_if = "is_false")]
    pub selected: bool,
    /// Toggle/checked state when the control is checkable (checkboxes, radio
    /// buttons, toggle buttons, or web ARIA `checked` groups/items).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// Extract a boolean ARIA property (such as `checked=true` or `selected=false`)
/// from UIA's semicolon-separated `AriaProperties` string.
pub fn parse_aria_bool(aria: &str, key: &str) -> Option<bool> {
    for entry in aria.split(';') {
        let Some((k, v)) = entry.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(key) {
            return match v.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "on" | "yes" => Some(true),
                "false" | "0" | "off" | "no" => Some(false),
                _ => None,
            };
        }
    }
    None
}

/// Map a UIA `ToggleState` ordinal (`0` = Off, `1` = On, `2` = Indeterminate)
/// to a boolean `checked` value.
pub fn toggle_state_to_checked(state: i32) -> Option<bool> {
    match state {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Build a child's structural signature from its parent's.
///
/// The ordinal keeps same-shaped siblings apart (a list of fifty identical rows
/// still gets fifty distinct signatures) while leaving out anything that changes
/// when the user edits content.
pub fn child_signature(
    parent: &str,
    ordinal: usize,
    control_type: &str,
    automation_id: &str,
) -> String {
    let mut out = String::with_capacity(parent.len() + 24);
    out.push_str(parent);
    out.push('/');
    out.push_str(&ordinal.to_string());
    out.push(':');
    out.push_str(control_type);
    if !automation_id.is_empty() {
        out.push('#');
        out.push_str(automation_id);
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiSnapshot {
    pub nodes: Vec<UiNode>,
    pub truncated: bool,
    /// Subtrees the bus did not answer for, so a shorter tree can say what is
    /// missing instead of looking complete. Empty means every node asked got a
    /// reply -- not that nothing was missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<Unreadable>,
}

/// One AT-SPI object the tree could not be read from.
///
/// Recorded when an application fails to answer, never when a control simply
/// does not implement an interface: a panel with no Component interface is the
/// normal case, and reporting that would bury the applications that actually hung.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Unreadable {
    /// Bus name the read was attempted against, when one was known.
    pub bus: String,
    /// AT-SPI object path, which is also the identity the index registry keys on.
    pub path: String,
    /// Which reads went unanswered, joined for a human.
    pub reason: String,
}

/// How many unreadable subtrees one observation names before falling back to a
/// count. Six is enough to show a pattern (one application, not scattered nodes)
/// without letting a stuck app crowd the tree out of the context window.
const MAX_UNREADABLE_NAMED: usize = 6;

/// Render the ledger for a model, or `None` when the bus answered everything.
pub fn unreadable_note(unreadable: &[Unreadable]) -> Option<String> {
    if unreadable.is_empty() {
        return None;
    }
    let mut out = String::from("! parts of this tree were not read:\n");
    for u in unreadable.iter().take(MAX_UNREADABLE_NAMED) {
        out.push_str(&format!(
            "  {} [{}] {}\n",
            u.path,
            if u.bus.is_empty() { "?" } else { &u.bus },
            u.reason
        ));
    }
    let more = unreadable.len().saturating_sub(MAX_UNREADABLE_NAMED);
    if more > 0 {
        out.push_str(&format!("  ...and {more} more unreadable subtree(s)\n"));
    }
    Some(out)
}

/// Snapshot of a control's actionable state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlState {
    pub name: String,
    pub control_type: String,
    pub enabled: bool,
    pub offscreen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_value: Option<f64>,
}

/// An action the toolkit answered, plus the control's state read back after it.
pub struct ActionReport {
    pub node: UiNode,
    pub effect: Effect,
    /// The state read back after the action, when the platform can read one.
    pub state: Option<ControlState>,
}

impl ActionReport {
    /// Produce a deterministic [`EffectWitness`] with recommended next recovery strategy.
    pub fn witness(&self, tree_stale: bool) -> EffectWitness {
        EffectWitness::from_action(self.effect, true, tree_stale)
    }
}

/// Advance logical depth only for semantically meaningful nodes so anonymous
/// Electron/WebView wrapper containers (`Group`/`Pane`/`Custom` with empty name
/// and automation id) do not burn through the logical `max_depth` budget.
///
/// A hard raw-depth ceiling (`max_raw_depth`) still guards against pathological
/// or cyclic provider trees.
pub fn next_walk_depths(
    logical_depth: usize,
    raw_depth: usize,
    control_type: &str,
    name: &str,
    automation_id: &str,
) -> (usize, usize) {
    let is_anonymous_wrapper = name.is_empty()
        && automation_id.is_empty()
        && matches!(control_type, "Pane" | "Group" | "Custom" | "Unknown");
    let next_logical = if is_anonymous_wrapper {
        logical_depth
    } else {
        logical_depth + 1
    };
    (next_logical, raw_depth + 1)
}

/// Hard raw-depth ceiling derived from a caller's logical `max_depth`.
pub fn max_raw_depth_for(max_depth: usize) -> usize {
    max_depth.saturating_mul(3).clamp(16, 48)
}

/// UIA property-caching scope chosen for a target application root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    Element,
    SubtreeShallow,
    SubtreeFull,
}

/// Adaptive UIA cache & timeout policy for a root window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachePolicy {
    pub scope: CacheScope,
    pub max_depth: usize,
    pub timeout_ms: u32,
}

impl CachePolicy {
    /// Choose UIA cache scope, depth bound, and COM timeout adaptively for an app root.
    ///
    /// Virtualized Electron/Chromium/WebView trees use `CacheScope::Element` with a
    /// strict 800ms timeout to prevent COM stalls; lightweight Win32 controls allow
    /// slightly deeper bounds and a 1500ms budget.
    pub fn policy_for_root(app_or_class: &str, title: &str) -> Self {
        let hay = format!(
            "{} {}",
            app_or_class.to_ascii_lowercase(),
            title.to_ascii_lowercase()
        );
        let heavy_web_or_electron = [
            "chrome",
            "msedge",
            "edge",
            "firefox",
            "electron",
            "vscode",
            "code",
            "cursor",
            "antigravity",
            "cef",
            "webview",
            "applicationframehost",
        ]
        .iter()
        .any(|needle| hay.contains(needle));
        if heavy_web_or_electron {
            return Self {
                scope: CacheScope::Element,
                max_depth: 10,
                timeout_ms: 800,
            };
        }
        let lightweight_win32 = [
            "notepad",
            "calc",
            "taskmgr",
            "#32770",
            "windowsterminal",
            "cmd",
        ]
        .iter()
        .any(|needle| hay.contains(needle));
        if lightweight_win32 {
            return Self {
                scope: CacheScope::SubtreeShallow,
                max_depth: 12,
                timeout_ms: 1500,
            };
        }
        Self {
            scope: CacheScope::Element,
            max_depth: 12,
            timeout_ms: 1200,
        }
    }
}

/// Recommended next recovery strategy derived from an [`EffectWitness`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryDisposition {
    Done,
    RetrySameTarget,
    RefreshTreeAndRetry,
    FallbackToCoordinates,
    Abort,
}

/// Paired post-action readback witness + deterministic retry recommendation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectWitness {
    pub effect: Effect,
    pub disposition: RetryDisposition,
    pub detail: String,
}

impl EffectWitness {
    pub fn from_action(effect: Effect, action_supported: bool, tree_stale: bool) -> Self {
        let (disposition, detail) = match (effect, action_supported, tree_stale) {
            (Effect::Changed, _, _) => (
                RetryDisposition::Done,
                "control state changed after action".to_string(),
            ),
            (_, _, true) => (
                RetryDisposition::RefreshTreeAndRetry,
                "target tree appears stale; re-read accessibility tree before retrying".to_string(),
            ),
            (_, false, false) => (
                RetryDisposition::FallbackToCoordinates,
                "control lacks requested semantic pattern; fall back to coordinate click/type"
                    .to_string(),
            ),
            (Effect::Unchanged, true, false) => (
                RetryDisposition::RetrySameTarget,
                "pattern succeeded but control state stayed identical".to_string(),
            ),
            (Effect::Unverifiable, true, false) => (
                RetryDisposition::Done,
                "action dispatched (readback unverifiable on this control)".to_string(),
            ),
        };
        Self {
            effect,
            disposition,
            detail,
        }
    }
}

/// The states an action is expected to be able to move.
///
/// `name` and `control_type` are left out on purpose: they identify the control, so
/// counting them would report `changed` for a control the action never touched.
fn states_equivalent(before: &ControlState, after: &ControlState) -> bool {
    before.enabled == after.enabled
        && before.offscreen == after.offscreen
        && before.toggle == after.toggle
        && before.expanded == after.expanded
        && match (before.range_value, after.range_value) {
            // total_cmp, not ==: a slider may answer with a NaN, and NaN != NaN
            // would invent a change that did not happen.
            (Some(a), Some(b)) => a.total_cmp(&b) == std::cmp::Ordering::Equal,
            (None, None) => true,
            _ => false,
        }
}

/// Judge an action from the control's own state before and after it.
///
/// `value` is deliberately not compared here -- setting text is judged against the
/// text asked for, by [`judge_text_effect`].
pub fn judge_effect(before: Option<&ControlState>, after: Option<&ControlState>) -> Effect {
    let (Some(before), Some(after)) = (before, after) else {
        // A missing readback is not evidence that nothing happened, and reporting
        // `unchanged` for it would talk the caller out of a retry.
        return Effect::Unverifiable;
    };
    if !states_equivalent(before, after) {
        return Effect::Changed;
    }
    // Nothing moved. That is only a claim about the action when the control
    // publishes a state an action could move: a plain button has no toggle and no
    // expand bit, so "identical before and after" would report `unchanged` for every
    // successful button press in the desktop -- a false negative that would teach
    // callers to ignore the verdict, which is how the original bug got trusted.
    if before.toggle.is_none()
        && before.expanded.is_none()
        && after.toggle.is_none()
        && after.expanded.is_none()
    {
        return Effect::Unverifiable;
    }
    Effect::Unchanged
}

/// Judge a text assignment by reading the text back.
///
/// Only the exact requested value counts as changed: a field that ends up holding
/// something else did not take the text, whatever the pattern replied. A platform
/// that does not read `value` at all answers `unverifiable` rather than guessing.
pub fn judge_text_effect(after: Option<&ControlState>, expected: &str) -> Effect {
    match after.and_then(|state| state.value.as_deref()) {
        Some(text) if text == expected => Effect::Changed,
        Some(_) => Effect::Unchanged,
        None => Effect::Unverifiable,
    }
}

/// Snapshot the control tree rooted at one window, so indexes are scoped to the
/// window the caller is about to act on rather than the whole desktop.
///
/// On Windows the window id is the HWND. AT-SPI has no window id, so the Linux
/// backend matches by process id first — the same `pid` the window list reports —
/// and falls back to the app and title the window list reported.
pub fn snapshot_window(
    id: u32,
    app: &str,
    title: &str,
    pid: u32,
    max_nodes: usize,
    max_depth: usize,
) -> Result<UiSnapshot> {
    #[cfg(windows)]
    {
        let _ = (app, title, pid);
        imp::snapshot_window(id, max_nodes, max_depth)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        atspi::snapshot_window(app, title, pid, max_nodes, max_depth)
    }
}

/// The control that currently owns keyboard focus, if any. Typing into the
/// wrong surface is the most common automation mistake, so callers are expected
/// to check this before sending text.
///
/// **Windows only.** Other platforms answer `Err(Unsupported)`, not `Ok(None)`:
/// `None` reads as "nothing has focus", which is exactly the false clean bill a
/// pre-flight check is supposed to avoid. Callers that treat it as advisory
/// should say so in whatever they report, the way `window_state` does.
pub fn focused_element() -> Result<Option<UiNode>> {
    #[cfg(windows)]
    {
        imp::focused()
    }
    #[cfg(not(windows))]
    {
        Err(cua_core::Error::Unsupported(
            "keyboard focus is read from UIA; the AT-SPI backend does not query it yet".into(),
        ))
    }
}

/// Semantic accessibility hit resolved at a screen coordinate or keyboard focus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointHit {
    pub node: UiNode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub is_password: bool,
}

/// Pure hit-tester over an accessibility snapshot: selects the smallest-area
/// visible node containing `(x, y)` (preferring leaf/interactive controls over
/// large window/pane wrappers) and extracts its nearest named ancestor container.
pub fn best_node_at_point(nodes: &[UiNode], x: i32, y: i32) -> Option<PointHit> {
    let mut best_idx: Option<usize> = None;
    let mut best_rank: (u8, i64, usize) = (u8::MAX, i64::MAX, 0);

    for (idx, node) in nodes.iter().enumerate() {
        let (nx, ny, nw, nh) = node.rect;
        if nw <= 0 || nh <= 0 {
            continue;
        }
        if x < nx || x >= nx.saturating_add(nw) || y < ny || y >= ny.saturating_add(nh) {
            continue;
        }
        let area = (nw as i64).saturating_mul(nh as i64);
        let wrapper_penalty = if matches!(
            node.control_type.as_str(),
            "Window" | "Pane" | "Group" | "Custom" | "Document" | "Frame" | "Application"
        ) && node.automation_id.is_empty()
        {
            1u8
        } else {
            0u8
        };
        let candidate_rank = (wrapper_penalty, area, usize::MAX - node.depth);
        if candidate_rank < best_rank {
            best_rank = candidate_rank;
            best_idx = Some(idx);
        }
    }

    let hit_idx = best_idx?;
    let hit = nodes[hit_idx].clone();
    let mut container = None;
    let mut target_depth = hit.depth;
    for prev in nodes[..hit_idx].iter().rev() {
        if prev.depth < target_depth {
            target_depth = prev.depth;
            if !prev.name.trim().is_empty()
                && matches!(
                    prev.control_type.as_str(),
                    "Dialog"
                        | "Group"
                        | "ToolBar"
                        | "Menu"
                        | "MenuBar"
                        | "TabItem"
                        | "Panel"
                        | "Pane"
                )
            {
                container = Some(prev.name.clone());
                break;
            }
        }
    }
    let is_password = hit.control_type.eq_ignore_ascii_case("PasswordText")
        || hit.name.to_ascii_lowercase().contains("password")
        || hit.name.contains("密码");
    Some(PointHit {
        node: hit,
        container,
        is_password,
    })
}

/// Resolve the semantic accessibility control under screen coordinates `(x, y)`.
pub fn node_at_point(
    x: i32,
    y: i32,
    window: Option<(u32, &str, &str, u32)>,
) -> Result<Option<PointHit>> {
    #[cfg(windows)]
    {
        let _ = window;
        imp::point_hit(x, y)
    }
    #[cfg(not(windows))]
    {
        let snap = match window {
            Some((id, app, title, pid)) => snapshot_window(id, app, title, pid, 400, 10)?,
            None => snapshot(400, 10)?,
        };
        Ok(best_node_at_point(&snap.nodes, x, y))
    }
}

/// Resolve the semantic accessibility control currently holding keyboard focus,
/// including `is_password` and parent container context.
pub fn focused_point_hit() -> Result<Option<PointHit>> {
    #[cfg(windows)]
    {
        imp::focused_hit()
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// What happened when a secondary action was performed. `state` is read back
/// from the control afterwards so the caller can verify instead of assuming.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecondaryOutcome {
    pub action: String,
    pub element: UiNode,
    /// Post-action state where the pattern exposes one: `expanded`,
    /// `collapsed`, `on`, `off`, `selected`, `normal`, `focused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The actions this element really supports, returned on success too so a
    /// caller that guessed wrong can correct itself from the same response.
    pub supported: Vec<String>,
}

/// Error payload for an unsupported secondary action: the caller gets the real
/// list instead of a bare failure.
#[derive(Debug, Clone)]
pub struct UnsupportedAction {
    pub requested: String,
    pub supported: Vec<String>,
    pub element: UiNode,
}

impl std::fmt::Display for UnsupportedAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.supported.is_empty() {
            write!(
                f,
                "`{}` is not available on this {} and it exposes no secondary actions",
                self.requested, self.element.control_type
            )
        } else {
            write!(
                f,
                "`{}` is not available on this {}; supported: {}",
                self.requested,
                self.element.control_type,
                self.supported.join(", ")
            )
        }
    }
}

/// Text a window's focused document exposes: what the user has selected and the
/// document body. Both are capped — they exist to save a second observation, not
/// to ship an entire file through a tool result.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TextContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_text: Option<String>,
}

/// Read the selection and document text of the control that owns focus inside
/// one window. Windows only; other platforms report nothing rather than failing.
pub fn text_context(window_id: u32) -> Result<TextContext> {
    #[cfg(windows)]
    {
        imp::text_context(window_id)
    }
    #[cfg(not(windows))]
    {
        let _ = window_id;
        Ok(TextContext::default())
    }
}

/// Perform a secondary accessibility action on the control identified by its
/// structural signature inside one window: expand a disclosure, raise a window,
/// scroll a pane, toggle a checkbox, select a list item, focus or invoke.
///
/// Signatures come from [`snapshot_window`]; indexes are not used here because
/// they are assigned by the caller and mean nothing to this crate.
pub fn secondary_action(window_id: u32, signature: &str, action: &str) -> Result<SecondaryOutcome> {
    #[cfg(windows)]
    {
        imp::secondary_action(window_id, signature, action)
    }
    #[cfg(not(windows))]
    {
        let _ = (window_id, signature, action);
        // `Unsupported`, not `InvalidAction`: this is a platform that has not
        // implemented the operation, which is a different fact from an engine
        // handing back a malformed action, and callers branch on it.
        Err(cua_core::Error::Unsupported(
            "perform_secondary_action is only implemented on Windows".into(),
        ))
    }
}

impl UiSnapshot {
    /// Compact prompt-friendly text, one node per line: an index the input tools
    /// accept, the hierarchy as indentation, then whatever state matters for
    /// choosing a target. Rectangles are physical screen pixels.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for n in &self.nodes {
            out.push_str(&format!("[{}] ", n.index));
            out.push_str(&"  ".repeat(n.depth));
            out.push_str(&n.control_type);
            if !n.name.is_empty() {
                let clean = cua_core::security::sanitize_untrusted_line(&n.name);
                if !clean.is_empty() {
                    out.push_str(&format!(" \"{}\"", truncate(&clean, 80)));
                }
            }
            if !n.automation_id.is_empty() {
                let clean_id = cua_core::security::sanitize_untrusted_line(&n.automation_id);
                if !clean_id.is_empty() {
                    out.push_str(&format!(" #{clean_id}"));
                }
            }
            if !n.value.is_empty() && n.value != n.name {
                let clean_val = cua_core::security::sanitize_untrusted_line(&n.value);
                if !clean_val.is_empty() {
                    out.push_str(&format!(" value=\"{}\"", truncate(&clean_val, 60)));
                }
            }
            if n.focused {
                out.push_str(" FOCUSED");
            }
            if let Some(checked) = n.checked {
                out.push_str(&format!(" checked={checked}"));
            }
            if n.selected {
                out.push_str(" selected=true");
            }
            if !n.actions.is_empty() {
                out.push_str(&format!(" actions={}", n.actions.join(",")));
            }
            let (x, y, w, h) = n.rect;
            if w > 0 && h > 0 {
                out.push_str(&format!(" ({x},{y},{w},{h})"));
            }
            out.push('\n');
        }
        if self.truncated {
            out.push_str("... (truncated)\n");
        }
        if let Some(note) = unreadable_note(&self.unreadable) {
            out.push_str(&note);
        }
        out
    }

    /// Tree-formatted lines for the controls that are currently selected or
    /// checked, so a caller can see a list's, tab strip's, or option group's
    /// active state without scanning the whole tree.
    pub fn selected_lines(&self) -> Vec<String> {
        let selected: Vec<UiNode> = self
            .nodes
            .iter()
            .filter(|n| n.selected || n.checked == Some(true))
            .cloned()
            .collect();
        if selected.is_empty() {
            return Vec::new();
        }
        UiSnapshot {
            nodes: selected,
            truncated: false,
            // A projection of nodes already read cannot add a new blind spot.
            unreadable: Vec::new(),
        }
        .to_text()
        .lines()
        .map(str::to_string)
        .collect()
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// Snapshot the desktop control tree, bounded by node count and depth.
///
/// Depth 2 is cheap enough for per-step model context; deeper walks can take
/// seconds on busy desktops.
pub fn snapshot(max_nodes: usize, max_depth: usize) -> Result<UiSnapshot> {
    #[cfg(windows)]
    {
        imp::snapshot(max_nodes, max_depth)
    }
    #[cfg(not(windows))]
    {
        atspi::snapshot(max_nodes, max_depth)
    }
}

/// Why a target did not resolve, said so the caller knows what to do next.
///
/// A walk that stopped short cannot support "there is no such control": that is
/// a claim about a tree nobody finished looking at. Both backends route their
/// misses through here so the answer cannot drift apart by platform.
pub(crate) fn miss_error(
    miss: crate::target::Miss,
    walked: usize,
    truncated: bool,
) -> cua_core::Error {
    if truncated && matches!(miss, crate::target::Miss::NotFound { .. }) {
        return cua_core::Error::Lookup(format!(
            "did not reach the control: {} -- the walk stopped after {} node(s) with the tree still truncated (max_nodes was set); raise max_nodes before concluding the control is absent",
            miss.to_reason(),
            walked
        ));
    }
    cua_core::Error::Lookup(format!(
        "{}{}",
        miss.to_reason(),
        if miss.worth_one_retry() {
            ""
        } else {
            "; this is not a stale-tree problem, so re-running will not resolve it"
        }
    ))
}

/// How far a target-addressed action searches when the caller does not choose.
///
/// Both AT-SPI and Windows UIA (`imp::with_hit` -> `walk_raw`) respect these
/// node/depth bounds; running out before matching is reported as "did not reach"
/// rather than "no such control".
pub const DEFAULT_ACTION_NODES: usize = 600;
pub const DEFAULT_ACTION_DEPTH: usize = 10;

/// How long to wait before re-reading a control that looks untouched right after an
/// answered action.
///
/// One retry, on both platforms: long enough for a toolkit that updates on the next
/// paint, short enough that the caller still gets its answer promptly. On AT-SPI
/// each read is a bounded D-Bus round trip, so the worst case this adds is one more
/// deadline, not an unbounded wait.
pub const EFFECT_SETTLE_MS: u64 = 200;

/// Invoke the one control a [`Target`] names, through its accessibility action.
///
/// Returns `None` when the control has no action to fire (caller should fall back
/// to a click). A search that ran out of tree before it ever met the control
/// answers `Err` and says so: that is not a missing action, and treating it as
/// one sends the caller to coordinates for a control nobody looked at. An
/// ambiguous target is an error too -- never the first match.
///
/// A `Some` report carries an [`Effect`] read back from the control. The action
/// answering is not the same fact as the control having done something, and the
/// two used to be reported as one.
pub fn invoke_target(
    target: &crate::target::Target,
    max_nodes: usize,
    max_depth: usize,
) -> Result<Option<ActionReport>> {
    invoke_target_in_window(None, target, max_nodes, max_depth)
}

/// Invoke the one control named by `target`, optionally scoped to `window_id`
/// on Windows so callers avoid a full desktop UIA root walk.
pub fn invoke_target_in_window(
    window_id: Option<u32>,
    target: &crate::target::Target,
    max_nodes: usize,
    max_depth: usize,
) -> Result<Option<ActionReport>> {
    #[cfg(windows)]
    {
        imp::invoke_target_in_window(window_id, target, max_nodes, max_depth)
    }
    #[cfg(not(windows))]
    {
        let _ = window_id;
        atspi::invoke_target(target, max_nodes, max_depth)
    }
}

/// Set the text of the one control a [`Target`] names, through its
/// Value/EditableText pattern. Returns `None` when the control does not expose
/// that pattern (caller can fall back to focus + typing); a search that stopped
/// before reaching it answers `Err`, per [`invoke_target`].
///
/// The report's [`Effect`] is judged against the text asked for, so
/// `unverifiable` on a platform that cannot read the field back is a statement
/// about the readback, not about the assignment.
pub fn set_value_target(
    target: &crate::target::Target,
    text: &str,
    max_nodes: usize,
    max_depth: usize,
) -> Result<Option<ActionReport>> {
    set_value_target_in_window(None, target, text, max_nodes, max_depth)
}

/// Set the text of `target`, optionally scoped to `window_id` on Windows to
/// avoid scanning unrelated desktop windows.
pub fn set_value_target_in_window(
    window_id: Option<u32>,
    target: &crate::target::Target,
    text: &str,
    max_nodes: usize,
    max_depth: usize,
) -> Result<Option<ActionReport>> {
    #[cfg(windows)]
    {
        imp::set_value_target_in_window(window_id, target, text, max_nodes, max_depth)
    }
    #[cfg(not(windows))]
    {
        let _ = window_id;
        atspi::set_value_target(target, text, max_nodes, max_depth)
    }
}

/// Center point `(x, y)` of a positive-area bounding rectangle, used by Tier 1
/// `ElementFromPointBuildCache` hit-testing.
pub fn resolved_node_center(rect: (i32, i32, i32, i32)) -> Option<(i32, i32)> {
    let (x, y, w, h) = rect;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some((x.saturating_add(w / 2), y.saturating_add(h / 2)))
}

/// Verify whether a live UIA/AT-SPI candidate matches a previously resolved
/// [`UiNode`] snapshot without relying on stale COM pointers.
pub fn resolved_node_matches(candidate: &UiNode, target: &UiNode) -> bool {
    if !target.control_type.is_empty()
        && !candidate.control_type.is_empty()
        && !candidate
            .control_type
            .eq_ignore_ascii_case(&target.control_type)
    {
        return false;
    }
    if !target.automation_id.is_empty() {
        return candidate.automation_id == target.automation_id;
    }
    if !target.name.is_empty() {
        return candidate.name == target.name;
    }
    !target.signature.is_empty() && candidate.signature == target.signature
}

/// Invoke an already-resolved [`UiNode`] using the 3-tier O(1) UIA funnel on
/// Windows (point hit-test -> AutomationId property query -> early-exit
/// signature walk) instead of rescanning the full window tree by name.
pub fn invoke_resolved_node(window_id: Option<u32>, node: &UiNode) -> Result<Option<ActionReport>> {
    #[cfg(windows)]
    {
        imp::invoke_resolved_node(window_id, node)
    }
    #[cfg(not(windows))]
    {
        let _ = window_id;
        let selector = if !node.automation_id.is_empty() {
            node.automation_id.as_str()
        } else if !node.name.is_empty() {
            node.name.as_str()
        } else {
            return Err(cua_core::Error::InvalidAction(
                "resolved node has no accessible name or automation id".into(),
            ));
        };
        atspi::invoke_target(
            &crate::target::Target::by_name(selector),
            DEFAULT_ACTION_NODES,
            DEFAULT_ACTION_DEPTH,
        )
    }
}

/// Set the text value of an already-resolved [`UiNode`] using the 3-tier O(1)
/// UIA funnel on Windows instead of rescanning the full window tree by name.
pub fn set_value_resolved_node(
    window_id: Option<u32>,
    node: &UiNode,
    text: &str,
) -> Result<Option<ActionReport>> {
    #[cfg(windows)]
    {
        imp::set_value_resolved_node(window_id, node, text)
    }
    #[cfg(not(windows))]
    {
        let _ = window_id;
        let selector = if !node.automation_id.is_empty() {
            node.automation_id.as_str()
        } else if !node.name.is_empty() {
            node.name.as_str()
        } else {
            return Err(cua_core::Error::InvalidAction(
                "resolved node has no accessible name or automation id".into(),
            ));
        };
        atspi::set_value_target(
            &crate::target::Target::by_name(selector),
            text,
            DEFAULT_ACTION_NODES,
            DEFAULT_ACTION_DEPTH,
        )
    }
}

/// Read common state fields from the one control a [`Target`] names.
///
/// Both platforms read enabled / offscreen / toggle / expanded; on AT-SPI `value`
/// and `range_value` are still `None`, because the text lives behind the Text
/// interface and a slider's number behind the Value one, neither of which is
/// queried here.
pub fn state_target(
    target: &crate::target::Target,
    max_nodes: usize,
    max_depth: usize,
) -> Result<Option<ControlState>> {
    #[cfg(windows)]
    {
        imp::state_target(target, max_nodes, max_depth)
    }
    #[cfg(not(windows))]
    {
        atspi::state_target(target, max_nodes, max_depth)
    }
}

/// Resolve the one control a [`Target`] names, without acting on it.
pub fn find_target(
    target: &crate::target::Target,
    max_nodes: usize,
    max_depth: usize,
) -> Result<UiNode> {
    find_target_in_window(None, target, max_nodes, max_depth)
}

pub fn find_target_in_window(
    window_id: Option<u32>,
    target: &crate::target::Target,
    max_nodes: usize,
    max_depth: usize,
) -> Result<UiNode> {
    #[cfg(windows)]
    {
        imp::find_target_in_window(window_id, target, max_nodes, max_depth)
    }
    #[cfg(not(windows))]
    {
        let _ = window_id;
        atspi::find_target(target, max_nodes, max_depth)
    }
}

/// Resolve a snapshot-scoped index to a node by taking a fresh snapshot.
pub fn node_at(index: usize, max_nodes: usize, max_depth: usize) -> Result<Option<UiNode>> {
    Ok(snapshot(max_nodes, max_depth)?
        .nodes
        .into_iter()
        .find(|node| node.index == index))
}

/// Bring a top-level window to the foreground. Uses the foreground thread
/// attachment trick because Windows blocks SetForegroundWindow from a
/// background process otherwise.
#[cfg(windows)]
pub fn focus_window(id: u32) -> Result<()> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
        SetForegroundWindow, ShowWindow, SwitchToThisWindow, SW_RESTORE,
    };

    if id == 0 {
        return Err(cua_core::Error::Capture("invalid window id 0".into()));
    }
    unsafe {
        let hwnd = HWND(id as *mut _);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if GetForegroundWindow() == hwnd {
            return Ok(());
        }
        // Windows only lets the foreground process call SetForegroundWindow.
        // Borrow the foreground thread's input queue for the call, then let go
        // immediately; attaching to the foreground (not the target) thread
        // avoids the deadlock seen when the target sits in a modal loop.
        let foreground = GetForegroundWindow();
        let foreground_thread = GetWindowThreadProcessId(foreground, None);
        let current = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != current
            && AttachThreadInput(current, foreground_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(current, foreground_thread, false);
        }
        if wait_for_foreground(hwnd, 300) {
            return Ok(());
        }
        // Last resort for windows that refuse plain activation.
        SwitchToThisWindow(hwnd, true);
        if wait_for_foreground(hwnd, 500) {
            return Ok(());
        }
        return Err(cua_core::Error::Capture(format!(
            "Windows refused to focus window {id}"
        )));
    }
    #[allow(unreachable_code)]
    Ok(())
}

/// Activation is asynchronous: the OS may report the new foreground window a
/// few frames after SetForegroundWindow returns. Poll instead of trusting the
/// instant, because input sent to a window that never came forward lands
/// somewhere else.
#[cfg(windows)]
fn wait_for_foreground(hwnd: windows::Win32::Foundation::HWND, timeout_ms: u64) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        if unsafe { GetForegroundWindow() } == hwnd {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

#[cfg(not(windows))]
pub fn focus_window(_id: u32) -> Result<()> {
    // A caller that routes on the error kind needs to see "this platform does not do
    // this", not "an engine produced a bad action" -- the first is a capability, the
    // second is a bug report, and `window_input` reads exactly this difference.
    Err(cua_core::Error::Unsupported(
        "focus_window is only implemented on Windows".into(),
    ))
}

/// Check whether the top-level window `id` currently owns the OS foreground.
#[cfg(windows)]
pub fn is_foreground_window(id: u32) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    if id == 0 {
        return false;
    }
    unsafe { GetForegroundWindow() == HWND(id as *mut _) }
}

#[cfg(not(windows))]
pub fn is_foreground_window(_id: u32) -> bool {
    true
}

/// Map a control-type id to a short readable name. UIA uses ids in the 50000
/// range; AT-SPI roles are small integers (see `AtspiRole`).
fn control_type_name(id: u32) -> &'static str {
    match id {
        // AT-SPI roles
        0 => "Invalid",
        4 => "Alert",
        7 => "CheckBox",
        11 => "ComboBox",
        16 => "Dialog",
        23 => "Frame",
        24 => "GlassPane",
        29 => "Label",
        31 => "List",
        32 => "ListItem",
        33 => "Menu",
        34 => "MenuBar",
        35 => "MenuItem",
        37 => "PageTab",
        39 => "Panel",
        42 => "PopupMenu",
        43 => "Button",
        44 => "ProgressBar",
        45 => "RadioButton",
        49 => "ScrollPane",
        50 => "Separator",
        51 => "Slider",
        54 => "StatusBar",
        55 => "Table",
        56 => "TableCell",
        61 => "Text",
        62 => "ToggleButton",
        63 => "ToolBar",
        65 => "ToolTip",
        66 => "Tree",
        67 => "TreeTable",
        69 => "Window",
        75 => "Application",
        79 => "Entry",
        80 => "Paragraph",
        81 => "Ruler",
        // UIA control types
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        _ => "Unknown",
    }
}

#[cfg(windows)]
mod imp {
    use super::{
        child_signature, control_type_name, judge_effect, judge_text_effect, ActionReport,
        ControlState, Effect, UiNode, UiSnapshot, EFFECT_SETTLE_MS,
    };
    use cua_core::{Error, Result};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomationElement, IUIAutomationValuePattern, UIA_ValuePatternId,
        UIA_PROPERTY_ID,
    };

    pub fn snapshot(max_nodes: usize, max_depth: usize) -> Result<UiSnapshot> {
        walk_snapshot(Root::Desktop, max_nodes, max_depth)
    }

    pub fn snapshot_window(id: u32, max_nodes: usize, max_depth: usize) -> Result<UiSnapshot> {
        walk_snapshot(Root::Window(id), max_nodes, max_depth)
    }

    fn walk_snapshot(root: Root, max_nodes: usize, max_depth: usize) -> Result<UiSnapshot> {
        let mut nodes = Vec::new();
        let (truncated, _) = walk(root, max_nodes, max_depth, |node, _element| {
            let mut node = node.clone();
            node.index = nodes.len();
            nodes.push(node);
            false
        })?;
        Ok(UiSnapshot {
            nodes,
            truncated,
            // UIA reads walk a live element tree and have no per-subtree blind
            // spot to report yet; only the AT-SPI backend keeps this ledger.
            unreadable: Vec::new(),
        })
    }

    /// Limits for signature lookup: an action target may sit deeper in the tree
    /// than a context snapshot is allowed to go, and giving up early would look
    /// like "the control vanished".
    const FIND_MAX_NODES: usize = 4_000;
    const FIND_MAX_DEPTH: usize = 32;

    /// Re-walk one window and return the live element whose structural
    /// signature matches. Acting through a fresh element matters: the cached
    /// element from an older snapshot may point at a control that has since been
    /// destroyed, and UIA would then act on nothing at all.
    pub fn element_for_signature(
        window_id: u32,
        signature: &str,
    ) -> Result<Option<(IUIAutomationElement, UiNode)>> {
        let mut found = None;
        walk(
            Root::Window(window_id),
            FIND_MAX_NODES,
            FIND_MAX_DEPTH,
            |node, element| {
                if node.signature == signature {
                    found = Some((element.clone(), node.clone()));
                    return true;
                }
                false
            },
        )?;
        Ok(found)
    }

    pub fn secondary_action(
        window_id: u32,
        signature: &str,
        action: &str,
    ) -> Result<super::SecondaryOutcome> {
        use windows::Win32::UI::Accessibility::{
            ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
            IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
            IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
            IUIAutomationTogglePattern, IUIAutomationWindowPattern, ScrollAmount_NoAmount,
            ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement, ToggleState_Off,
            ToggleState_On, UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_ScrollPatternId,
            UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_WindowPatternId,
            WindowVisualState_Normal,
        };

        let Some((element, node)) = element_for_signature(window_id, signature)? else {
            return Err(Error::InvalidAction(format!(
                "no control matching signature `{signature}` in window {window_id}; re-run window_state"
            )));
        };
        let supported = node.actions.clone();
        let requested = action.trim().to_string();
        let key = normalize_action(&requested);
        if !supported.iter().any(|a| normalize_action(a) == key) {
            return Err(Error::InvalidAction(
                super::UnsupportedAction {
                    requested,
                    supported,
                    element: node,
                }
                .to_string(),
            ));
        }

        let state: Option<String> = match key.as_str() {
            "invoke" => {
                let pattern: IUIAutomationInvokePattern =
                    unsafe { element.GetCurrentPatternAs(UIA_InvokePatternId) }
                        .map_err(|e| Error::Capture(format!("UIA Invoke pattern: {e}")))?;
                unsafe { pattern.Invoke() }
                    .map_err(|e| Error::Capture(format!("UIA Invoke failed: {e}")))?;
                None
            }
            "expand" | "collapse" => {
                let pattern: IUIAutomationExpandCollapsePattern =
                    unsafe { element.GetCurrentPatternAs(UIA_ExpandCollapsePatternId) }
                        .map_err(|e| Error::Capture(format!("UIA ExpandCollapse pattern: {e}")))?;
                if key == "expand" {
                    unsafe { pattern.Expand() }
                        .map_err(|e| Error::Capture(format!("UIA Expand failed: {e}")))?;
                } else {
                    unsafe { pattern.Collapse() }
                        .map_err(|e| Error::Capture(format!("UIA Collapse failed: {e}")))?;
                }
                unsafe { pattern.CurrentExpandCollapseState() }
                    .ok()
                    .map(|s| {
                        if s == ExpandCollapseState_Expanded {
                            "expanded".to_string()
                        } else if s == ExpandCollapseState_Collapsed {
                            "collapsed".to_string()
                        } else {
                            "partially_expanded".to_string()
                        }
                    })
            }
            "raise" => {
                let pattern: IUIAutomationWindowPattern =
                    unsafe { element.GetCurrentPatternAs(UIA_WindowPatternId) }
                        .map_err(|e| Error::Capture(format!("UIA Window pattern: {e}")))?;
                unsafe { pattern.SetWindowVisualState(WindowVisualState_Normal) }
                    .map_err(|e| Error::Capture(format!("UIA Raise failed: {e}")))?;
                Some("normal".to_string())
            }
            "scrollup" | "scrolldown" | "scrollleft" | "scrollright" => {
                let pattern: IUIAutomationScrollPattern =
                    unsafe { element.GetCurrentPatternAs(UIA_ScrollPatternId) }
                        .map_err(|e| Error::Capture(format!("UIA Scroll pattern: {e}")))?;
                let (horizontal, vertical) = match key.as_str() {
                    "scrollup" => (ScrollAmount_NoAmount, ScrollAmount_SmallDecrement),
                    "scrolldown" => (ScrollAmount_NoAmount, ScrollAmount_SmallIncrement),
                    "scrollleft" => (ScrollAmount_SmallDecrement, ScrollAmount_NoAmount),
                    _ => (ScrollAmount_SmallIncrement, ScrollAmount_NoAmount),
                };
                unsafe { pattern.Scroll(horizontal, vertical) }
                    .map_err(|e| Error::Capture(format!("UIA Scroll failed: {e}")))?;
                let h = unsafe { pattern.CurrentHorizontalScrollPercent() }.unwrap_or(-1.0);
                let v = unsafe { pattern.CurrentVerticalScrollPercent() }.unwrap_or(-1.0);
                Some(format!("scroll {h:.1}%/{v:.1}%"))
            }
            "toggle" => {
                let pattern: IUIAutomationTogglePattern =
                    unsafe { element.GetCurrentPatternAs(UIA_TogglePatternId) }
                        .map_err(|e| Error::Capture(format!("UIA Toggle pattern: {e}")))?;
                unsafe { pattern.Toggle() }
                    .map_err(|e| Error::Capture(format!("UIA Toggle failed: {e}")))?;
                unsafe { pattern.CurrentToggleState() }.ok().map(|s| {
                    if s == ToggleState_On {
                        "on".to_string()
                    } else if s == ToggleState_Off {
                        "off".to_string()
                    } else {
                        "indeterminate".to_string()
                    }
                })
            }
            "select" => {
                let pattern: IUIAutomationSelectionItemPattern =
                    unsafe { element.GetCurrentPatternAs(UIA_SelectionItemPatternId) }
                        .map_err(|e| Error::Capture(format!("UIA SelectionItem pattern: {e}")))?;
                unsafe { pattern.Select() }
                    .map_err(|e| Error::Capture(format!("UIA Select failed: {e}")))?;
                unsafe { pattern.CurrentIsSelected() }
                    .ok()
                    .map(|b| {
                        if b.as_bool() {
                            "selected"
                        } else {
                            "not_selected"
                        }
                    })
                    .map(str::to_string)
            }
            "focus" => {
                unsafe { element.SetFocus() }
                    .map_err(|e| Error::Capture(format!("UIA SetFocus failed: {e}")))?;
                Some("focused".to_string())
            }
            other => {
                return Err(Error::InvalidAction(format!(
                    "`{other}` is not a supported secondary action"
                )))
            }
        };

        Ok(super::SecondaryOutcome {
            action: requested,
            element: node,
            state,
            supported,
        })
    }

    /// Action names arrive with arbitrary spacing and case ("Scroll Up",
    /// "scroll_up", "SCROLLUP"). Compare on a single normalized form.
    fn normalize_action(action: &str) -> String {
        action
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    }

    /// The element that owns keyboard focus right now.
    pub fn focused() -> Result<Option<UiNode>> {
        let automation = create_automation(1200)?;
        Ok(unsafe { automation.GetFocusedElement() }
            .ok()
            .map(|el| element_to_node(&el)))
    }

    pub fn focused_hit() -> Result<Option<super::PointHit>> {
        let automation = create_automation(800)?;
        let Ok(el) = (unsafe { automation.GetFocusedElement() }) else {
            return Ok(None);
        };
        Ok(Some(build_point_hit(&automation, &el)))
    }

    pub fn point_hit(x: i32, y: i32) -> Result<Option<super::PointHit>> {
        use windows::Win32::Foundation::POINT;
        let automation = create_automation(800)?;
        let Ok(el) = (unsafe { automation.ElementFromPoint(POINT { x, y }) }) else {
            return Ok(None);
        };
        Ok(Some(build_point_hit(&automation, &el)))
    }

    fn build_point_hit(
        automation: &windows::Win32::UI::Accessibility::IUIAutomation,
        el: &IUIAutomationElement,
    ) -> super::PointHit {
        let node = element_to_node(el);
        let is_password = unsafe { el.CurrentIsPassword() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let mut container = None;
        if let Ok(walker) = unsafe { automation.RawViewWalker() } {
            let mut cur = el.clone();
            for _ in 0..4 {
                let Ok(parent) = (unsafe { walker.GetParentElement(&cur) }) else {
                    break;
                };
                let ctype = unsafe { parent.CurrentControlType() }
                    .map(|id| control_type_name(id.0 as u32))
                    .unwrap_or("Unknown");
                if ctype == "Window" {
                    break;
                }
                let pname = unsafe { parent.CurrentName() }
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                if !pname.trim().is_empty()
                    && matches!(
                        ctype,
                        "Dialog" | "Group" | "ToolBar" | "Menu" | "MenuBar" | "TabItem" | "Pane"
                    )
                {
                    container = Some(pname);
                    break;
                }
                cur = parent;
            }
        }
        super::PointHit {
            node,
            container,
            is_password,
        }
    }

    /// Selection and document text via the Text pattern.
    ///
    /// The focused element is tried first, then the window root, then a handful
    /// of text-bearing controls from the tree: providers disagree about which
    /// element owns the pattern (Chromium answers on the root, document editors
    /// usually only on the nested Document control), so stopping after two probes
    /// would report "no text" for most apps.
    pub fn text_context(window_id: u32) -> Result<super::TextContext> {
        use windows::Win32::Foundation::HWND;

        const SELECTION_MAX: i32 = 4_000;
        const DOCUMENT_MAX: i32 = 8_000;

        let automation = create_automation(1200)?;

        let mut candidates: Vec<IUIAutomationElement> = Vec::new();
        candidates.extend(unsafe { automation.GetFocusedElement() }.ok());
        candidates.extend(unsafe { automation.ElementFromHandle(HWND(window_id as *mut _)) }.ok());

        if let Some(context) = read_text(&candidates, SELECTION_MAX, DOCUMENT_MAX) {
            return Ok(context);
        }

        // Bounded, and only reached when the cheap probes missed: walking the
        // tree again costs a second UIA round trip per level.
        candidates = text_candidates(window_id)?;
        Ok(read_text(&candidates, SELECTION_MAX, DOCUMENT_MAX).unwrap_or_default())
    }

    /// The first element among `candidates` that answers the Text pattern with
    /// something worth returning.
    fn read_text(
        candidates: &[IUIAutomationElement],
        selection_max: i32,
        document_max: i32,
    ) -> Option<super::TextContext> {
        use windows::Win32::UI::Accessibility::{IUIAutomationTextPattern, UIA_TextPatternId};

        for element in candidates {
            let Ok(pattern) = (unsafe {
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            }) else {
                continue;
            };
            let selected_text = first_selection_text(&pattern, selection_max);
            let document_text = unsafe { pattern.DocumentRange() }
                .ok()
                .and_then(|range| unsafe { range.GetText(document_max) }.ok())
                .map(|b| super::truncate(&b.to_string(), document_max as usize));
            if selected_text.is_none() && document_text.is_none() {
                continue;
            }
            return Some(super::TextContext {
                selected_text,
                document_text,
            });
        }
        None
    }

    /// Text-bearing controls worth probing for the Text pattern, in document
    /// order, capped at a few per window.
    fn text_candidates(window_id: u32) -> Result<Vec<IUIAutomationElement>> {
        let mut found = Vec::new();
        walk(Root::Window(window_id), 400, 16, |node, element| {
            if matches!(
                node.control_type.as_str(),
                "Document" | "Edit" | "Text" | "ComboBox" | "List" | "Table"
            ) {
                found.push(element.clone());
                if found.len() >= 6 {
                    return true;
                }
            }
            false
        })?;
        Ok(found)
    }

    /// The first range of the current selection, as text.
    fn first_selection_text(
        pattern: &windows::Win32::UI::Accessibility::IUIAutomationTextPattern,
        max: i32,
    ) -> Option<String> {
        let array = unsafe { pattern.GetSelection() }.ok()?;
        if unsafe { array.Length() }.unwrap_or(0) <= 0 {
            return None;
        }
        let range = unsafe { array.GetElement(0) }.ok()?;
        let text = unsafe { range.GetText(max) }.ok()?.to_string();
        if text.is_empty() {
            None
        } else {
            Some(super::truncate(&text, max as usize))
        }
    }

    /// One control the walk reached, kept with the live element it was read from.
    ///
    /// The element *is* the identity: acting on it takes no second lookup by
    /// name, which is how an address ends up on a different control that happens
    /// to share the name. `ancestors` is nearest-first, for `container` filtering.
    struct Hit {
        node: UiNode,
        element: IUIAutomationElement,
        ancestors: Vec<String>,
    }

    /// Resolve a target against a live UIA walk, then act on the exact element
    /// the walk met.
    ///
    /// No `FindFirst`-by-name shortcut survives here: that is the engine choosing
    /// which same-named control the caller meant. Ambiguity is an error.
    fn with_hit<T>(
        target: &crate::target::Target,
        max_nodes: usize,
        max_depth: usize,
        act: impl FnOnce(&Hit) -> Result<T>,
    ) -> Result<T> {
        with_hit_in_window(None, target, max_nodes, max_depth, act)
    }

    fn with_hit_in_window<T>(
        window_id: Option<u32>,
        target: &crate::target::Target,
        max_nodes: usize,
        max_depth: usize,
        act: impl FnOnce(&Hit) -> Result<T>,
    ) -> Result<T> {
        let mut hits: Vec<Hit> = Vec::new();
        let (walked, truncated) = walk_raw_root(
            window_id,
            max_nodes,
            max_depth,
            |node, element, ancestors| {
                hits.push(Hit {
                    node: node.clone(),
                    element: element.clone(),
                    ancestors: ancestors.to_vec(),
                });
                false
            },
        )?;
        let facts: Vec<crate::target::Facts<'_>> = hits
            .iter()
            .map(|hit| crate::target::Facts {
                name: &hit.node.name,
                role: &hit.node.control_type,
                automation_id: &hit.node.automation_id,
                ancestors: &hit.ancestors,
            })
            .collect();
        let chosen = crate::target::select(&facts, target)
            .map_err(|miss| super::miss_error(miss, walked, truncated))?;
        act(&hits[chosen])
    }

    pub fn find_target_in_window(
        window_id: Option<u32>,
        target: &crate::target::Target,
        max_nodes: usize,
        max_depth: usize,
    ) -> Result<UiNode> {
        with_hit_in_window(window_id, target, max_nodes, max_depth, |hit| {
            Ok(hit.node.clone())
        })
    }

    fn invoke_live_element(
        element: &IUIAutomationElement,
        node: &UiNode,
    ) -> Result<Option<ActionReport>> {
        use windows::Win32::UI::Accessibility::{IUIAutomationInvokePattern, UIA_InvokePatternId};
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

        let pattern: windows::core::Result<IUIAutomationInvokePattern> =
            unsafe { element.GetCurrentPatternAs(UIA_InvokePatternId) };
        match pattern {
            Ok(p) => {
                // Read the control and foreground HWND before the action so
                // focus/dialog transitions register as Changed in O(1) without
                // paying EFFECT_SETTLE_MS or a verification screenshot.
                let before = state_of(element);
                let fg_before = unsafe { GetForegroundWindow() }.0 as usize;
                unsafe { p.Invoke() }
                    .map_err(|e| Error::Capture(format!("UIA Invoke failed: {e}")))?;
                let fg_after = unsafe { GetForegroundWindow() }.0 as usize;
                let mut after = state_of(element);
                let mut effect = if fg_after != 0 && fg_after != fg_before {
                    Effect::Changed
                } else {
                    judge_effect(Some(&before), Some(&after))
                };
                if effect == Effect::Unchanged {
                    // A provider that updates on the next paint can look
                    // untouched to an immediate read, so give it one short wait.
                    std::thread::sleep(std::time::Duration::from_millis(EFFECT_SETTLE_MS));
                    let fg_settled = unsafe { GetForegroundWindow() }.0 as usize;
                    after = state_of(element);
                    effect = if fg_settled != 0 && fg_settled != fg_before {
                        Effect::Changed
                    } else {
                        judge_effect(Some(&before), Some(&after))
                    };
                }
                Ok(Some(ActionReport {
                    node: node.clone(),
                    effect,
                    state: Some(after),
                }))
            }
            // The control was reached and has no Invoke pattern. That is the
            // one honest `None`: the caller falls back to a click.
            Err(_) => Ok(None),
        }
    }

    fn set_value_live_element(
        element: &IUIAutomationElement,
        node: &UiNode,
        text: &str,
    ) -> Result<Option<ActionReport>> {
        use windows::core::BSTR;
        use windows::Win32::UI::Accessibility::{IUIAutomationValuePattern, UIA_ValuePatternId};

        let pattern: windows::core::Result<IUIAutomationValuePattern> =
            unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId) };
        match pattern {
            Ok(p) => {
                unsafe { p.SetValue(&BSTR::from(text)) }
                    .map_err(|e| Error::Capture(format!("UIA SetValue failed: {e}")))?;
                let after = state_of(element);
                Ok(Some(ActionReport {
                    effect: judge_text_effect(Some(&after), text),
                    state: Some(after),
                    node: node.clone(),
                }))
            }
            Err(_) => Ok(None),
        }
    }

    fn facts_to_node(facts: Facts, target: &UiNode) -> UiNode {
        UiNode {
            index: target.index,
            depth: target.depth,
            control_type: facts.control_type,
            name: facts.name,
            automation_id: facts.automation_id,
            rect: facts.rect,
            signature: target.signature.clone(),
            value: facts.value,
            actions: facts.actions,
            focused: facts.focused,
            selected: facts.selected,
            checked: facts.checked,
        }
    }

    /// 3-tier O(1) UIA element resolution funnel for an already-resolved [`UiNode`]:
    /// 1. `ElementFromPointBuildCache` at `target.rect` center (walking up to 2 ancestors) + identity check.
    /// 2. `CreatePropertyCondition(UIA_AutomationIdPropertyId)` + `FindAllBuildCache` under the window root.
    /// 3. Early-exit signature walk via `element_for_signature`.
    fn resolve_live_element_for_node(
        window_id: Option<u32>,
        target: &UiNode,
    ) -> Result<Option<(IUIAutomationElement, UiNode)>> {
        use windows::Win32::Foundation::{HWND, POINT};
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::Accessibility::{TreeScope_Subtree, UIA_AutomationIdPropertyId};

        let automation = create_automation(1200)?;
        let cache = cache_request(&automation)?;

        // Tier 1: O(1) point hit-test at the control's cached rectangle center.
        if let Some((cx, cy)) = super::resolved_node_center(target.rect) {
            if let Ok(mut current) =
                unsafe { automation.ElementFromPointBuildCache(POINT { x: cx, y: cy }, &cache) }
            {
                let walker = unsafe { automation.RawViewWalker() }.ok();
                for step in 0..=2 {
                    let facts = if step == 0 {
                        let cached = cached_facts(&current);
                        if cached.control_type == "Unknown"
                            && cached.name.is_empty()
                            && cached.automation_id.is_empty()
                        {
                            live_facts(&current)
                        } else {
                            cached
                        }
                    } else {
                        cached_facts(&current)
                    };
                    let cand = facts_to_node(facts, target);
                    if super::resolved_node_matches(&cand, target) {
                        return Ok(Some((current, cand)));
                    }
                    let Some(ref w) = walker else {
                        break;
                    };
                    let Ok(parent) = (unsafe { w.GetParentElementBuildCache(&current, &cache) })
                    else {
                        break;
                    };
                    current = parent;
                }
            }
        }

        // Tier 2: Direct AutomationId property query scoped to the window root.
        if !target.automation_id.is_empty() {
            let root = match window_id {
                Some(id) => unsafe {
                    automation.ElementFromHandleBuildCache(HWND(id as *mut _), &cache)
                },
                None => unsafe { automation.GetRootElementBuildCache(&cache) },
            };
            if let Ok(root) = root {
                let variant = VARIANT::from(target.automation_id.as_str());
                if let Ok(cond) = unsafe {
                    automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &variant)
                } {
                    if let Ok(arr) =
                        unsafe { root.FindAllBuildCache(TreeScope_Subtree, &cond, &cache) }
                    {
                        let len = unsafe { arr.Length() }.unwrap_or(0);
                        let mut matches = Vec::new();
                        for idx in 0..len {
                            if let Ok(el) = unsafe { arr.GetElement(idx) } {
                                let cand = facts_to_node(cached_facts(&el), target);
                                if super::resolved_node_matches(&cand, target) {
                                    matches.push((el, cand));
                                }
                            }
                        }
                        if matches.len() == 1 {
                            return Ok(matches.into_iter().next());
                        }
                        if !target.name.is_empty() {
                            if let Some(exact) =
                                matches.into_iter().find(|(_, n)| n.name == target.name)
                            {
                                return Ok(Some(exact));
                            }
                        }
                    }
                }
            }
        }

        // Tier 3: Early-exit signature walk inside the owning window.
        if let (Some(wid), false) = (window_id, target.signature.is_empty()) {
            if let Some(hit) = element_for_signature(wid, &target.signature)? {
                return Ok(Some(hit));
            }
        }

        Ok(None)
    }

    pub fn invoke_resolved_node(
        window_id: Option<u32>,
        node: &UiNode,
    ) -> Result<Option<ActionReport>> {
        let Some((element, live_node)) = resolve_live_element_for_node(window_id, node)? else {
            return Err(Error::InvalidAction(format!(
                "resolved control `{}` ({}) not found via O(1) UIA funnel",
                node.name, node.control_type
            )));
        };
        invoke_live_element(&element, &live_node)
    }

    pub fn set_value_resolved_node(
        window_id: Option<u32>,
        node: &UiNode,
        text: &str,
    ) -> Result<Option<ActionReport>> {
        let Some((element, live_node)) = resolve_live_element_for_node(window_id, node)? else {
            return Err(Error::InvalidAction(format!(
                "resolved control `{}` ({}) not found via O(1) UIA funnel",
                node.name, node.control_type
            )));
        };
        set_value_live_element(&element, &live_node, text)
    }

    pub fn invoke_target_in_window(
        window_id: Option<u32>,
        target: &crate::target::Target,
        max_nodes: usize,
        max_depth: usize,
    ) -> Result<Option<ActionReport>> {
        with_hit_in_window(window_id, target, max_nodes, max_depth, |hit| {
            invoke_live_element(&hit.element, &hit.node)
        })
    }

    pub fn set_value_target_in_window(
        window_id: Option<u32>,
        target: &crate::target::Target,
        text: &str,
        max_nodes: usize,
        max_depth: usize,
    ) -> Result<Option<ActionReport>> {
        with_hit_in_window(window_id, target, max_nodes, max_depth, |hit| {
            set_value_live_element(&hit.element, &hit.node, text)
        })
    }

    pub fn state_target(
        target: &crate::target::Target,
        max_nodes: usize,
        max_depth: usize,
    ) -> Result<Option<ControlState>> {
        with_hit(target, max_nodes, max_depth, |hit| {
            Ok(Some(state_of(&hit.element)))
        })
    }

    /// Every state read for an element the caller already holds.
    ///
    /// An action has to read the same control before and after firing it; re-finding
    /// it by name would walk the desktop twice more for numbers already in hand.
    fn state_of(element: &IUIAutomationElement) -> ControlState {
        use windows::Win32::UI::Accessibility::{
            ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
            ExpandCollapseState_PartiallyExpanded, IUIAutomationExpandCollapsePattern,
            IUIAutomationRangeValuePattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
            ToggleState_Indeterminate, ToggleState_Off, ToggleState_On,
            UIA_ExpandCollapsePatternId, UIA_RangeValuePatternId, UIA_TogglePatternId,
            UIA_ValuePatternId,
        };

        let node = element_to_node(element);

        let toggle = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        }
        .ok()
        .and_then(|p| unsafe { p.CurrentToggleState().ok() })
        .map(|s| {
            if s == ToggleState_On {
                "on"
            } else if s == ToggleState_Off {
                "off"
            } else if s == ToggleState_Indeterminate {
                "indeterminate"
            } else {
                "unknown"
            }
        })
        .map(str::to_string)
        .or_else(|| {
            node.checked.map(|c| {
                if c {
                    "on".to_string()
                } else {
                    "off".to_string()
                }
            })
        });

        let value =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .ok()
                .and_then(|p| unsafe { p.CurrentValue().ok() })
                .map(|b| b.to_string());

        let expanded = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            )
        }
        .ok()
        .and_then(|p| unsafe { p.CurrentExpandCollapseState().ok() })
        .map(|s| {
            if s == ExpandCollapseState_Expanded {
                "expanded"
            } else if s == ExpandCollapseState_Collapsed {
                "collapsed"
            } else if s == ExpandCollapseState_PartiallyExpanded {
                "partially_expanded"
            } else {
                "leaf"
            }
        })
        .map(str::to_string);

        let range_value = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
        }
        .ok()
        .and_then(|p| unsafe { p.CurrentValue().ok() });

        ControlState {
            name: node.name,
            control_type: node.control_type,
            enabled: unsafe { element.CurrentIsEnabled() }
                .map(|b| b.as_bool())
                .unwrap_or(false),
            offscreen: unsafe { element.CurrentIsOffscreen() }
                .map(|b| b.as_bool())
                .unwrap_or(false),
            toggle,
            value,
            expanded,
            range_value,
        }
    }

    fn live_checked(
        el: &IUIAutomationElement,
        control_type: &str,
        selection_selected: bool,
    ) -> Option<bool> {
        use windows::Win32::UI::Accessibility::{IUIAutomationTogglePattern, UIA_TogglePatternId};

        if let Ok(pattern) =
            unsafe { el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) }
        {
            if let Ok(state) = unsafe { pattern.CurrentToggleState() } {
                return super::toggle_state_to_checked(state.0);
            }
        }
        if let Ok(aria) = unsafe { el.CurrentAriaProperties() } {
            let aria_str = aria.to_string();
            if let Some(checked) = super::parse_aria_bool(&aria_str, "checked") {
                return Some(checked);
            }
        }
        if matches!(control_type, "RadioButton" | "CheckBox") {
            return Some(selection_selected);
        }
        None
    }

    fn element_to_node(el: &IUIAutomationElement) -> UiNode {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationSelectionItemPattern, UIA_SelectionItemPatternId,
        };

        let control_type = unsafe { el.CurrentControlType() }
            .map(|id| control_type_name(id.0 as u32))
            .unwrap_or("Unknown")
            .to_string();
        let selection_selected = unsafe {
            el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        }
        .ok()
        .and_then(|p| unsafe { p.CurrentIsSelected().ok() })
        .map(|b| b.as_bool())
        .or_else(|| {
            unsafe { el.CurrentAriaProperties() }
                .ok()
                .and_then(|b| super::parse_aria_bool(&b.to_string(), "selected"))
        })
        .unwrap_or(false);
        let checked = live_checked(el, &control_type, selection_selected);

        UiNode {
            index: 0,
            depth: 0,
            control_type,
            name: unsafe { el.CurrentName() }
                .map(|b| b.to_string())
                .unwrap_or_default(),
            automation_id: unsafe { el.CurrentAutomationId() }
                .map(|b| b.to_string())
                .unwrap_or_default(),
            rect: unsafe { el.CurrentBoundingRectangle() }
                .map(|r| (r.left, r.top, r.right - r.left, r.bottom - r.top))
                .unwrap_or((0, 0, 0, 0)),
            signature: String::new(),
            value: unsafe {
                el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            }
            .ok()
            .and_then(|p| unsafe { p.CurrentValue().ok() })
            .map(|b| super::truncate(&b.to_string(), 160))
            .unwrap_or_default(),
            actions: current_actions(el),
            focused: unsafe { el.CurrentHasKeyboardFocus() }
                .map(|b| b.as_bool())
                .unwrap_or(false),
            selected: selection_selected,
            checked,
        }
    }

    /// Which secondary actions an element exposes, read live. Only used on the
    /// single-element paths (`find`, `invoke`, `focused`), where a handful of
    /// pattern probes is free; the tree walk uses cached availability instead.
    /// Text a field currently holds.
    ///
    /// Read live rather than from the cache: providers such as Win11 Notepad's
    /// edit control answer the cached Value pattern with an empty string, which
    /// made a typed value invisible to the tree and the diff. Live reads are
    /// restricted to the control types where a value is short and meaningful, so
    /// a document-sized text body is never pulled into a snapshot.
    fn node_value(el: &IUIAutomationElement, control_type: &str) -> String {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationValuePattern, UIA_IsValuePatternAvailablePropertyId,
        };

        if !matches!(control_type, "Edit" | "ComboBox" | "Spinner") {
            return String::new();
        }
        if !cached_flag(el, UIA_IsValuePatternAvailablePropertyId) {
            return String::new();
        }
        let Ok(pattern) =
            (unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) })
        else {
            return String::new();
        };
        let value = unsafe { pattern.CurrentValue() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        super::truncate(&value, 160)
    }

    /// Read a cached boolean property. UIA hands these back as a VARIANT, so go
    /// through the OLE conversion helper instead of poking at the union.
    ///
    /// `None` means the property did not arrive in the cache, which is different
    /// from a cached `false`; callers that must not mistake one for the other ask
    /// this, the rest use [`cached_flag`].
    fn cached_bool(el: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Option<bool> {
        use windows::Win32::System::Variant::{VariantClear, VariantToBooleanWithDefault};
        let Ok(mut variant) = (unsafe { el.GetCachedPropertyValue(property) }) else {
            return None;
        };
        let value = unsafe { VariantToBooleanWithDefault(&variant, false) }.as_bool();
        let _ = unsafe { VariantClear(&mut variant) };
        Some(value)
    }

    fn cached_flag(el: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> bool {
        cached_bool(el, property).unwrap_or(false)
    }

    /// Read a cached integer property the same way.
    ///
    /// Pattern *state* is read through properties rather than
    /// `GetCachedPatternAs`: on real providers (Explorer's list items, Notepad's
    /// edit) the cached pattern interface comes back empty even when the state
    /// property is populated, which silently turned every `selected` and
    /// expanded-state read into "false".
    fn cached_int(el: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Option<i32> {
        use windows::Win32::System::Variant::{VariantClear, VariantToInt32};
        let Ok(mut variant) = (unsafe { el.GetCachedPropertyValue(property) }) else {
            return None;
        };
        let value = unsafe { VariantToInt32(&variant) }.ok();
        let _ = unsafe { VariantClear(&mut variant) };
        value
    }

    /// Secondary actions from cached pattern-availability flags. Probing patterns
    /// live costs one cross-process COM call each, which turns a 200-node walk
    /// into seconds; the availability flags arrive with the children.
    fn cached_actions(el: &IUIAutomationElement) -> Vec<String> {
        use windows::Win32::UI::Accessibility::{
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            UIA_IsExpandCollapsePatternAvailablePropertyId, UIA_IsInvokePatternAvailablePropertyId,
            UIA_IsScrollPatternAvailablePropertyId, UIA_IsSelectionItemPatternAvailablePropertyId,
            UIA_IsTogglePatternAvailablePropertyId, UIA_IsWindowPatternAvailablePropertyId,
            UIA_ScrollHorizontallyScrollablePropertyId, UIA_ScrollVerticallyScrollablePropertyId,
        };

        let mut actions = Vec::new();
        if cached_flag(el, UIA_IsInvokePatternAvailablePropertyId) {
            actions.push("Invoke".to_string());
        }
        if cached_flag(el, UIA_IsExpandCollapsePatternAvailablePropertyId) {
            // ExpandCollapseState: 0 collapsed, 1 expanded, 2 partially
            // expanded, 3 leaf node. Only the direction that is actually
            // available is advertised, so the caller never asks to collapse
            // something that is already closed.
            match cached_int(el, UIA_ExpandCollapseExpandCollapseStatePropertyId) {
                Some(0) => actions.push("Expand".to_string()),
                Some(1) => actions.push("Collapse".to_string()),
                _ => {
                    actions.push("Expand".to_string());
                    actions.push("Collapse".to_string());
                }
            }
        }
        if cached_flag(el, UIA_IsScrollPatternAvailablePropertyId) {
            if cached_flag(el, UIA_ScrollVerticallyScrollablePropertyId) {
                actions.push("Scroll Up".to_string());
                actions.push("Scroll Down".to_string());
            }
            if cached_flag(el, UIA_ScrollHorizontallyScrollablePropertyId) {
                actions.push("Scroll Left".to_string());
                actions.push("Scroll Right".to_string());
            }
        }
        if cached_flag(el, UIA_IsTogglePatternAvailablePropertyId) {
            actions.push("Toggle".to_string());
        }
        if cached_flag(el, UIA_IsSelectionItemPatternAvailablePropertyId) {
            actions.push("Select".to_string());
        }
        if cached_flag(el, UIA_IsWindowPatternAvailablePropertyId) {
            actions.push("Raise".to_string());
        }
        if unsafe { el.CachedIsKeyboardFocusable() }
            .map(|b| b.as_bool())
            .unwrap_or(false)
        {
            actions.push("Focus".to_string());
        }
        actions
    }

    /// Which secondary actions an element exposes, read live. Only used on the
    /// single-element paths (`find`, `invoke`, `focused`), where a handful of
    /// pattern probes is free; the tree walk uses cached availability instead.
    fn current_actions(el: &IUIAutomationElement) -> Vec<String> {
        use windows::Win32::UI::Accessibility::{
            ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
            IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
            IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
            IUIAutomationTogglePattern, IUIAutomationWindowPattern, UIA_ExpandCollapsePatternId,
            UIA_InvokePatternId, UIA_ScrollPatternId, UIA_SelectionItemPatternId,
            UIA_TogglePatternId, UIA_WindowPatternId,
        };

        let mut actions = Vec::new();
        if unsafe { el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
            .is_ok()
        {
            actions.push("Invoke".to_string());
        }
        if let Ok(pattern) = unsafe {
            el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            )
        } {
            match unsafe { pattern.CurrentExpandCollapseState() } {
                Ok(s) if s == ExpandCollapseState_Expanded => actions.push("Collapse".to_string()),
                Ok(s) if s == ExpandCollapseState_Collapsed => actions.push("Expand".to_string()),
                _ => {
                    actions.push("Expand".to_string());
                    actions.push("Collapse".to_string());
                }
            }
        }
        if let Ok(pattern) =
            unsafe { el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) }
        {
            if unsafe { pattern.CurrentVerticallyScrollable() }
                .map(|b| b.as_bool())
                .unwrap_or(false)
            {
                actions.push("Scroll Up".to_string());
                actions.push("Scroll Down".to_string());
            }
            if unsafe { pattern.CurrentHorizontallyScrollable() }
                .map(|b| b.as_bool())
                .unwrap_or(false)
            {
                actions.push("Scroll Left".to_string());
                actions.push("Scroll Right".to_string());
            }
        }
        if unsafe { el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) }
            .is_ok()
        {
            actions.push("Toggle".to_string());
        }
        if unsafe {
            el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        }
        .is_ok()
        {
            actions.push("Select".to_string());
        }
        if unsafe { el.GetCurrentPatternAs::<IUIAutomationWindowPattern>(UIA_WindowPatternId) }
            .is_ok()
        {
            actions.push("Raise".to_string());
        }
        if unsafe { el.CurrentIsKeyboardFocusable() }
            .map(|b| b.as_bool())
            .unwrap_or(false)
        {
            actions.push("Focus".to_string());
        }
        actions
    }

    /// Everything the walk needs to know about one element, gathered either from
    /// the cache (descendants) or live (the root).
    struct Facts {
        name: String,
        control_type: String,
        automation_id: String,
        rect: (i32, i32, i32, i32),
        value: String,
        actions: Vec<String>,
        focused: bool,
        selected: bool,
        checked: Option<bool>,
    }

    /// Whether a control is part of the current selection, from the cache.
    fn cached_selected(el: &IUIAutomationElement, aria_props: Option<&str>) -> bool {
        use windows::Win32::UI::Accessibility::UIA_SelectionItemIsSelectedPropertyId;
        if cached_flag(el, UIA_SelectionItemIsSelectedPropertyId) {
            return true;
        }
        aria_props
            .and_then(|aria| super::parse_aria_bool(aria, "selected"))
            .unwrap_or(false)
    }

    /// Cached toggle/checked state from UIA `ToggleState`, web `AriaProperties`,
    /// or `SelectionItem` on radio/checkbox controls.
    fn cached_checked(
        el: &IUIAutomationElement,
        control_type: &str,
        selection_selected: bool,
        aria_props: Option<&str>,
    ) -> Option<bool> {
        use windows::Win32::UI::Accessibility::{
            UIA_IsTogglePatternAvailablePropertyId, UIA_ToggleToggleStatePropertyId,
        };
        if cached_flag(el, UIA_IsTogglePatternAvailablePropertyId) {
            if let Some(state) = cached_int(el, UIA_ToggleToggleStatePropertyId) {
                if let Some(checked) = super::toggle_state_to_checked(state) {
                    return Some(checked);
                }
            }
        }
        if let Some(aria) = aria_props {
            if let Some(checked) = super::parse_aria_bool(aria, "checked") {
                return Some(checked);
            }
        }
        if matches!(control_type, "RadioButton" | "CheckBox") {
            return Some(selection_selected);
        }
        None
    }

    fn cached_facts(el: &IUIAutomationElement) -> Facts {
        let control_type = unsafe { el.CachedControlType() }
            .map(|id| control_type_name(id.0 as u32))
            .unwrap_or("Unknown")
            .to_string();
        let aria_props = unsafe { el.CachedAriaProperties() }
            .ok()
            .map(|b| b.to_string())
            .filter(|s| !s.is_empty());
        let selected = cached_selected(el, aria_props.as_deref());
        let checked = cached_checked(el, &control_type, selected, aria_props.as_deref());
        Facts {
            name: unsafe { el.CachedName() }
                .map(|b| b.to_string())
                .unwrap_or_default(),
            control_type: control_type.clone(),
            automation_id: unsafe { el.CachedAutomationId() }
                .map(|b| b.to_string())
                .unwrap_or_default(),
            rect: unsafe { el.CachedBoundingRectangle() }
                .map(|r| (r.left, r.top, r.right - r.left, r.bottom - r.top))
                .unwrap_or((0, 0, 0, 0)),
            value: node_value(el, &control_type),
            actions: cached_actions(el),
            focused: unsafe { el.CachedHasKeyboardFocus() }
                .map(|b| b.as_bool())
                .unwrap_or(false),
            selected,
            checked,
        }
    }

    fn live_facts(el: &IUIAutomationElement) -> Facts {
        let node = element_to_node(el);
        Facts {
            name: node.name,
            control_type: node.control_type,
            automation_id: node.automation_id,
            rect: node.rect,
            value: node.value,
            actions: node.actions,
            focused: node.focused,
            selected: node.selected,
            checked: node.checked,
        }
    }

    /// What the walk should be rooted at.
    enum Root {
        Desktop,
        Window(u32),
    }

    /// Every property both tree walks read, batched into one cache request.
    ///
    /// Fetching properties through the cache is what makes a walk practical
    /// (36s -> under 1s in practice); live `CurrentX()` getters cost a
    /// cross-process call per property per node.
    ///
    /// TreeScope_Element is deliberate: with TreeScope_Children only the root's
    /// immediate children arrive with cached properties, and `GetCachedChildren`
    /// on those children returns an empty array, which silently flattens every
    /// tree to one level (menus looked empty, Explorer looked like four panes).
    fn cache_request(
        automation: &windows::Win32::UI::Accessibility::IUIAutomation,
    ) -> Result<windows::Win32::UI::Accessibility::IUIAutomationCacheRequest> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationCacheRequest, TreeScope_Element, UIA_AriaPropertiesPropertyId,
            UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_HasKeyboardFocusPropertyId,
            UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId,
            UIA_IsExpandCollapsePatternAvailablePropertyId, UIA_IsInvokePatternAvailablePropertyId,
            UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId,
            UIA_IsScrollPatternAvailablePropertyId, UIA_IsSelectionItemPatternAvailablePropertyId,
            UIA_IsTogglePatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
            UIA_IsWindowPatternAvailablePropertyId, UIA_NamePropertyId,
            UIA_ScrollHorizontallyScrollablePropertyId, UIA_ScrollVerticallyScrollablePropertyId,
            UIA_SelectionItemIsSelectedPropertyId, UIA_ToggleToggleStatePropertyId,
        };

        let cache: IUIAutomationCacheRequest = unsafe { automation.CreateCacheRequest() }
            .map_err(|e| Error::Capture(format!("UIA cache request: {e}")))?;
        unsafe {
            cache
                .AddProperty(UIA_NamePropertyId)
                .and_then(|_| cache.AddProperty(UIA_ControlTypePropertyId))
                .and_then(|_| cache.AddProperty(UIA_AutomationIdPropertyId))
                .and_then(|_| cache.AddProperty(UIA_BoundingRectanglePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsOffscreenPropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsEnabledPropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsControlElementPropertyId))
                .and_then(|_| cache.AddProperty(UIA_HasKeyboardFocusPropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsKeyboardFocusablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsInvokePatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsExpandCollapsePatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsScrollPatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsTogglePatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsSelectionItemPatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsWindowPatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_IsValuePatternAvailablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_ExpandCollapseExpandCollapseStatePropertyId))
                .and_then(|_| cache.AddProperty(UIA_ScrollVerticallyScrollablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_ScrollHorizontallyScrollablePropertyId))
                .and_then(|_| cache.AddProperty(UIA_SelectionItemIsSelectedPropertyId))
                .and_then(|_| cache.AddProperty(UIA_ToggleToggleStatePropertyId))
                .and_then(|_| cache.AddProperty(UIA_AriaPropertiesPropertyId))
                .and_then(|_| cache.SetTreeScope(TreeScope_Element))
                .map_err(|e| Error::Capture(format!("UIA cache setup: {e}")))?;
        }
        Ok(cache)
    }

    /// Depth-first walk in document order. `visit` returns true to stop early
    /// and receives the live element so callers can act on the exact node they
    /// matched instead of re-finding it by name.
    static FIRST_TOUCH: std::sync::OnceLock<()> = std::sync::OnceLock::new();

    fn first_touch() {
        FIRST_TOUCH.get_or_init(|| {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        });
    }

    thread_local! {
        static CACHED_UIA: std::cell::RefCell<Option<windows::Win32::UI::Accessibility::IUIAutomation>> =
            const { std::cell::RefCell::new(None) };
    }

    fn create_automation(
        timeout_ms: u32,
    ) -> Result<windows::Win32::UI::Accessibility::IUIAutomation> {
        use windows::core::Interface as _;
        use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation, IUIAutomation2};

        first_touch();
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if let Some(cached) = CACHED_UIA.with(|slot| slot.borrow().clone()) {
            if let Ok(uia2) = cached.cast::<IUIAutomation2>() {
                let _ = unsafe { uia2.SetTransactionTimeout(timeout_ms) };
                let _ = unsafe { uia2.SetConnectionTimeout(timeout_ms) };
            }
            return Ok(cached);
        }

        let created = if let Ok(uia2) = unsafe {
            CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        } {
            let _ = unsafe { uia2.SetTransactionTimeout(timeout_ms) };
            let _ = unsafe { uia2.SetConnectionTimeout(timeout_ms) };
            uia2.cast::<IUIAutomation>()
                .map_err(|e| Error::Capture(format!("UIA cast: {e}")))?
        } else {
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| Error::Capture(format!("UIA init: {e}")))?
        };
        CACHED_UIA.with(|slot| {
            *slot.borrow_mut() = Some(created.clone());
        });
        Ok(created)
    }

    fn window_is_responsive(hwnd: windows::Win32::Foundation::HWND, timeout_ms: u32) -> bool {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL,
        };
        let res = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                timeout_ms.max(200),
                None,
            )
        };
        res.0 != 0
    }

    fn hwnd_labels(hwnd: windows::Win32::Foundation::HWND) -> (String, String) {
        use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowTextW};
        let mut class = [0u16; 128];
        let clen = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        let mut title = [0u16; 256];
        let tlen = unsafe { GetWindowTextW(hwnd, &mut title) }.max(0) as usize;
        (
            String::from_utf16_lossy(&class[..clen]),
            String::from_utf16_lossy(&title[..tlen]),
        )
    }

    fn walk(
        root_kind: Root,
        max_nodes: usize,
        max_depth: usize,
        mut visit: impl FnMut(&UiNode, &IUIAutomationElement) -> bool,
    ) -> Result<(bool, bool)> {
        use windows::Win32::UI::Accessibility::TreeScope_Children;

        let policy = match root_kind {
            Root::Desktop => super::CachePolicy {
                scope: super::CacheScope::Element,
                max_depth: 10,
                timeout_ms: 1200,
            },
            Root::Window(id) => {
                let hwnd = windows::Win32::Foundation::HWND(id as *mut _);
                let (class, title) = hwnd_labels(hwnd);
                let policy = super::CachePolicy::policy_for_root(&class, &title);
                if !window_is_responsive(hwnd, policy.timeout_ms) {
                    return Err(Error::Capture(format!(
                        "window {id} ({class}) did not respond to SendMessageTimeoutW within {}ms (SMTO_ABORTIFHUNG)",
                        policy.timeout_ms
                    )));
                }
                policy
            }
        };
        let max_depth = max_depth.min(policy.max_depth);

        let automation = create_automation(policy.timeout_ms)?;
        let cache = cache_request(&automation)?;
        let anywhere = unsafe { automation.CreateTrueCondition() }
            .map_err(|e| Error::Capture(format!("UIA condition: {e}")))?;

        let root = match root_kind {
            Root::Desktop => unsafe { automation.GetRootElementBuildCache(&cache) },
            Root::Window(id) => unsafe {
                automation.ElementFromHandleBuildCache(
                    windows::Win32::Foundation::HWND(id as *mut _),
                    &cache,
                )
            },
        }
        .map_err(|e| Error::Capture(format!("UIA root: {e}")))?;

        let max_raw_depth = super::max_raw_depth_for(max_depth);
        let mut visited = 0usize;
        let mut truncated = false;
        let mut stack: Vec<(IUIAutomationElement, usize, usize, String, usize)> =
            vec![(root, 0, 0, String::new(), 0)];

        while let Some((element, depth, raw_depth, parent_signature, ordinal)) = stack.pop() {
            if visited >= max_nodes {
                truncated = true;
                break;
            }
            if depth > max_depth || raw_depth > max_raw_depth {
                truncated = true;
                continue;
            }

            // The element a BuildCache walk is rooted at comes back with empty
            // cached properties — TreeScope_Children populates descendants only —
            // so read the root live. Hosted apps answer with a hollow placeholder
            // either way and are filtered out below.
            let facts = if raw_depth == 0 {
                live_facts(&element)
            } else {
                let offscreen = unsafe { element.CachedIsOffscreen() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if offscreen {
                    continue;
                }
                cached_facts(&element)
            };
            let signature = child_signature(
                &parent_signature,
                ordinal,
                &facts.control_type,
                &facts.automation_id,
            );
            let (child_logical_depth, child_raw_depth) = super::next_walk_depths(
                depth,
                raw_depth,
                &facts.control_type,
                &facts.name,
                &facts.automation_id,
            );

            // Skip anonymous chrome to keep the tree readable. A hollow root is
            // skipped too: hosted apps (WinUI inside ApplicationFrameHost) answer
            // with a placeholder element that has no name or rectangle, and its
            // window title and bounds already come from the window list.
            if !(facts.name.is_empty() && facts.automation_id.is_empty() && facts.rect.2 == 0) {
                visited += 1;
                let node = UiNode {
                    index: 0,
                    depth,
                    control_type: facts.control_type,
                    name: facts.name,
                    automation_id: facts.automation_id,
                    rect: facts.rect,
                    signature: signature.clone(),
                    value: facts.value,
                    actions: facts.actions,
                    focused: facts.focused,
                    selected: facts.selected,
                    checked: facts.checked,
                };
                if visit(&node, &element) {
                    return Ok((truncated, true));
                }
            }

            if let Ok(array) =
                unsafe { element.FindAllBuildCache(TreeScope_Children, &anywhere, &cache) }
            {
                let len = unsafe { array.Length() }.unwrap_or(0).max(0) as usize;
                let mut children = Vec::new();
                for i in 0..len {
                    if let Ok(child) = unsafe { array.GetElement(i as i32) } {
                        children.push((child, i));
                    }
                    if children.len() >= max_nodes {
                        truncated = true;
                        break;
                    }
                }
                for (child, child_ordinal) in children.into_iter().rev() {
                    stack.push((
                        child,
                        child_logical_depth,
                        child_raw_depth,
                        signature.clone(),
                        child_ordinal,
                    ));
                }
            }
        }

        Ok((truncated, false))
    }

    /// Depth-first walk for identity resolution, over the raw view.
    ///
    /// Every element this yields is a node the walker itself handed back, so the
    /// caller acts on that exact element instead of asking UIA to find the name
    /// again -- a second lookup applies an ambiguous question to a tree that may
    /// have moved on, which is how an address lands on another control.
    ///
    /// Candidates are limited to control elements, the set `window_state` shows,
    /// so a target cannot reach something the observation never offered. Raw-view
    /// nodes that are not controls are still descended through, because their
    /// children may be controls. `ancestors` is nearest-first for `container`
    /// filtering. Returns (candidates visited, walk was cut short).
    fn walk_raw_root(
        window_id: Option<u32>,
        max_nodes: usize,
        max_depth: usize,
        mut visit: impl FnMut(&UiNode, &IUIAutomationElement, &[String]) -> bool,
    ) -> Result<(usize, bool)> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Accessibility::UIA_IsControlElementPropertyId;

        let policy = match window_id {
            Some(id) => {
                let hwnd = HWND(id as *mut _);
                let (class, title) = hwnd_labels(hwnd);
                let policy = super::CachePolicy::policy_for_root(&class, &title);
                if !window_is_responsive(hwnd, policy.timeout_ms) {
                    return Err(Error::Capture(format!(
                        "window {id} ({class}) did not respond to SendMessageTimeoutW within {}ms (SMTO_ABORTIFHUNG)",
                        policy.timeout_ms
                    )));
                }
                policy
            }
            None => super::CachePolicy {
                scope: super::CacheScope::Element,
                max_depth: 12,
                timeout_ms: 1500,
            },
        };
        let effective_max_depth = max_depth.min(policy.max_depth.max(max_depth.min(16)));
        let max_raw_depth = super::max_raw_depth_for(effective_max_depth);

        let automation = create_automation(policy.timeout_ms)?;
        let cache = cache_request(&automation)?;
        let walker = unsafe { automation.RawViewWalker() }
            .map_err(|e| Error::Capture(format!("UIA raw view walker: {e}")))?;
        let root = match window_id {
            Some(id) => unsafe {
                automation.ElementFromHandleBuildCache(HWND(id as *mut _), &cache)
            },
            None => unsafe { automation.GetRootElementBuildCache(&cache) },
        }
        .map_err(|e| Error::Capture(format!("UIA root: {e}")))?;

        let mut visited = 0usize;
        let mut truncated = false;
        let mut stack: Vec<(IUIAutomationElement, usize, usize, Vec<String>)> =
            vec![(root, 0, 0, Vec::new())];

        while let Some((element, depth, raw_depth, ancestors)) = stack.pop() {
            if visited >= max_nodes {
                truncated = true;
                break;
            }
            if depth > effective_max_depth || raw_depth > max_raw_depth {
                truncated = true;
                continue;
            }

            // The root of a BuildCache walk comes back with empty cached
            // properties, so it is read live, as in `walk`.
            let facts = if raw_depth == 0 {
                live_facts(&element)
            } else {
                let offscreen = unsafe { element.CachedIsOffscreen() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if offscreen {
                    continue;
                }
                cached_facts(&element)
            };

            // A provider that does not cache the flag leaves it unknown; treat
            // that as "could be a control" rather than silently hiding the tree.
            let is_control = raw_depth == 0
                || cached_bool(&element, UIA_IsControlElementPropertyId).unwrap_or(true);
            let (child_logical_depth, child_raw_depth) = super::next_walk_depths(
                depth,
                raw_depth,
                &facts.control_type,
                &facts.name,
                &facts.automation_id,
            );

            let mut child_ancestors = Vec::with_capacity(ancestors.len() + 1);
            if is_control && !facts.name.is_empty() {
                child_ancestors.push(facts.name.clone());
            }
            child_ancestors.extend(ancestors.iter().cloned());

            // Same filter as `walk`: anonymous shell holes carry no usable address.
            let hollow =
                facts.name.is_empty() && facts.automation_id.is_empty() && facts.rect.2 == 0;
            if is_control && !hollow {
                visited += 1;
                let node = UiNode {
                    index: 0,
                    depth,
                    control_type: facts.control_type,
                    name: facts.name,
                    automation_id: facts.automation_id,
                    rect: facts.rect,
                    signature: String::new(),
                    value: facts.value,
                    actions: facts.actions,
                    focused: facts.focused,
                    selected: facts.selected,
                    checked: facts.checked,
                };
                if visit(&node, &element, &ancestors) {
                    return Ok((visited, truncated));
                }
            }

            let mut children = Vec::new();
            let mut next = unsafe { walker.GetFirstChildElementBuildCache(&element, &cache) }.ok();
            while let Some(child) = next {
                if children.len() >= max_nodes {
                    truncated = true;
                    break;
                }
                next = unsafe { walker.GetNextSiblingElementBuildCache(&child, &cache) }.ok();
                children.push(child);
            }
            for child in children.into_iter().rev() {
                stack.push((
                    child,
                    child_logical_depth,
                    child_raw_depth,
                    child_ancestors.clone(),
                ));
            }
        }

        Ok((visited, truncated))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_aria_bool, toggle_state_to_checked, CachePolicy, CacheScope, Effect, EffectWitness,
        RetryDisposition, UiNode, UiSnapshot,
    };

    fn sample_node(index: usize, control_type: &str, name: &str) -> UiNode {
        UiNode {
            index,
            depth: 0,
            control_type: control_type.into(),
            name: name.into(),
            automation_id: String::new(),
            rect: (10, 20, 100, 30),
            signature: format!("/{index}:{control_type}"),
            value: String::new(),
            actions: Vec::new(),
            focused: false,
            selected: false,
            checked: None,
        }
    }

    #[test]
    fn to_text_renders_inline_checked_and_selected() {
        let mut group_checked = sample_node(67, "Group", "");
        group_checked.checked = Some(true);
        group_checked.rect = (0, 0, 0, 0);

        let mut radio_unchecked = sample_node(68, "RadioButton", "Option B");
        radio_unchecked.checked = Some(false);

        let mut list_selected = sample_node(69, "ListItem", "Choice 1");
        list_selected.selected = true;

        let snap = UiSnapshot {
            nodes: vec![group_checked, radio_unchecked, list_selected],
            truncated: false,
            unreadable: Vec::new(),
        };

        let text = snap.to_text();
        assert!(
            text.contains("[67] Group checked=true\n"),
            "expected inline checked=true on Group, got:\n{text}"
        );
        assert!(
            text.contains("[68] RadioButton \"Option B\" checked=false (10,20,100,30)\n"),
            "expected inline checked=false on RadioButton, got:\n{text}"
        );
        assert!(
            text.contains("[69] ListItem \"Choice 1\" selected=true (10,20,100,30)\n"),
            "expected inline selected=true on ListItem, got:\n{text}"
        );

        let selected = snap.selected_lines();
        assert_eq!(selected.len(), 2);
        assert!(selected[0].contains("[67] Group checked=true"));
        assert!(selected[1].contains("[69] ListItem \"Choice 1\" selected=true"));
    }

    #[test]
    fn parse_aria_bool_and_toggle_state_helpers() {
        assert_eq!(
            parse_aria_bool("role=radio;checked=true;posinset=1", "checked"),
            Some(true)
        );
        assert_eq!(
            parse_aria_bool("checked=false;disabled=false", "checked"),
            Some(false)
        );
        assert_eq!(parse_aria_bool("checked=mixed", "checked"), None);
        assert_eq!(toggle_state_to_checked(0), Some(false));
        assert_eq!(toggle_state_to_checked(1), Some(true));
        assert_eq!(toggle_state_to_checked(2), None);
    }

    #[test]
    fn adaptive_cache_policy_and_effect_witness_cover_electron_and_native() {
        let chrome = CachePolicy::policy_for_root("Chrome_WidgetWin_1", "Google Chrome");
        assert_eq!(chrome.scope, CacheScope::Element);
        assert_eq!(chrome.timeout_ms, 800);
        assert_eq!(chrome.max_depth, 10);

        let electron = CachePolicy::policy_for_root("ApplicationFrameHost", "VS Code");
        assert_eq!(electron.scope, CacheScope::Element);

        let notepad = CachePolicy::policy_for_root("Notepad", "Untitled - Notepad");
        assert_eq!(notepad.scope, CacheScope::SubtreeShallow);
        assert_eq!(notepad.timeout_ms, 1500);

        let w_ok = EffectWitness::from_action(Effect::Changed, true, false);
        assert_eq!(w_ok.disposition, RetryDisposition::Done);

        let w_stale = EffectWitness::from_action(Effect::Unchanged, true, true);
        assert_eq!(w_stale.disposition, RetryDisposition::RefreshTreeAndRetry);

        let w_fallback = EffectWitness::from_action(Effect::Unverifiable, false, false);
        assert_eq!(
            w_fallback.disposition,
            RetryDisposition::FallbackToCoordinates
        );

        let w_retry = EffectWitness::from_action(Effect::Unchanged, true, false);
        assert_eq!(w_retry.disposition, RetryDisposition::RetrySameTarget);

        // Anonymous Electron wrapper containers should not consume logical depth.
        assert_eq!(super::next_walk_depths(3, 5, "Group", "", ""), (3, 6));
        assert_eq!(super::next_walk_depths(3, 5, "Pane", "", ""), (3, 6));
        assert_eq!(super::next_walk_depths(3, 5, "Button", "Save", ""), (4, 6));
        assert_eq!(super::next_walk_depths(3, 5, "Group", "", "panel1"), (4, 6));
        assert_eq!(super::max_raw_depth_for(10), 30);
        assert_eq!(super::max_raw_depth_for(20), 48);

        let report = super::ActionReport {
            node: sample_node(1, "Button", "Save"),
            effect: Effect::Changed,
            state: None,
        };
        assert_eq!(report.witness(false).disposition, RetryDisposition::Done);
        assert_eq!(report.witness(true).disposition, RetryDisposition::Done);
    }

    #[test]
    fn best_node_at_point_prefers_smallest_interactive_control_and_finds_container() {
        let mut win = sample_node(0, "Window", "App");
        win.depth = 0;
        win.rect = (0, 0, 800, 600);

        let mut toolbar = sample_node(1, "ToolBar", "Main Toolbar");
        toolbar.depth = 1;
        toolbar.rect = (0, 0, 800, 48);

        let mut save_btn = sample_node(2, "Button", "Save");
        save_btn.depth = 2;
        save_btn.automation_id = "BtnSave".into();
        save_btn.rect = (20, 8, 64, 32);

        let nodes = vec![win, toolbar, save_btn];
        let hit = super::best_node_at_point(&nodes, 40, 20).expect("hit save button");
        assert_eq!(hit.node.control_type, "Button");
        assert_eq!(hit.node.name, "Save");
        assert_eq!(hit.container.as_deref(), Some("Main Toolbar"));
        assert!(!hit.is_password);
        assert!(super::best_node_at_point(&nodes, 900, 900).is_none());
    }

    #[test]
    fn resolved_node_center_and_identity_matching() {
        assert_eq!(
            super::resolved_node_center((100, 200, 80, 40)),
            Some((140, 220))
        );
        assert_eq!(super::resolved_node_center((10, 20, 0, 40)), None);
        assert_eq!(super::resolved_node_center((10, 20, 40, -1)), None);

        let mut target = sample_node(5, "Button", "Save");
        target.automation_id = "btnSave".into();
        let mut same_id = sample_node(99, "Button", "Save (Modified)");
        same_id.automation_id = "btnSave".into();
        assert!(super::resolved_node_matches(&same_id, &target));

        let mut wrong_type = same_id.clone();
        wrong_type.control_type = "Edit".into();
        assert!(!super::resolved_node_matches(&wrong_type, &target));

        let mut wrong_id = same_id.clone();
        wrong_id.automation_id = "btnCancel".into();
        assert!(!super::resolved_node_matches(&wrong_id, &target));

        // Without automation_id, falls back to exact name + control_type match.
        let by_name = sample_node(3, "Button", "OK");
        let cand_ok = sample_node(4, "Button", "OK");
        let cand_cancel = sample_node(5, "Button", "Cancel");
        assert!(super::resolved_node_matches(&cand_ok, &by_name));
        assert!(!super::resolved_node_matches(&cand_cancel, &by_name));
    }
}
