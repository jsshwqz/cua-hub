//! Desktop UI automation, observation, window, control, input, and screen-capture MCP tools.

use cua_core::{Action, Effect, Point};
use serde_json::{json, Value};

use super::chain::record_agent_cursor;
use super::protocol::{tool_err, tool_ok};
use crate::{elements, observations};

pub(super) fn ensure_on_screen(x: i64, y: i64) -> std::result::Result<(), Value> {
    let screen = cua_io::primary_display_metrics().map_err(tool_err)?;
    if x < 0 || y < 0 || x >= screen.width as i64 || y >= screen.height as i64 {
        return Err(tool_err(format!(
            "point ({x},{y}) is outside the screen ({}x{})",
            screen.width, screen.height
        )));
    }
    Ok(())
}

/// Traversal budget for a target-addressed action, so a caller can widen it and
/// -- more usefully -- narrow it in a test. A walk that runs out answers
/// "did not reach", which must never be read as "this control has no pattern".
pub(super) fn action_limits(args: &Value) -> (usize, usize) {
    (
        args["max_nodes"]
            .as_u64()
            .map(|n| n.clamp(1, 100_000) as usize)
            .unwrap_or(cua_engine_access::DEFAULT_ACTION_NODES),
        args["max_depth"]
            .as_u64()
            .map(|d| d.clamp(1, 64) as usize)
            .unwrap_or(cua_engine_access::DEFAULT_ACTION_DEPTH),
    )
}

/// Phrase what an action visibly did, from the state read back off the control.
///
/// `unchanged` is not "failed": the audit's panel button answered the pattern and
/// opened nothing, and a caller has to be able to see that difference without
/// taking a screenshot. `unverifiable` says the readback was unavailable, which is
/// a statement about this platform, not about the action.
pub(super) fn effect_note(report: &cua_engine_access::ActionReport, text_write: bool) -> String {
    let mut readback = Vec::new();
    if let Some(state) = &report.state {
        if let Some(toggle) = &state.toggle {
            readback.push(format!("toggle={toggle}"));
        }
        if let Some(expanded) = &state.expanded {
            readback.push(format!("expanded={expanded}"));
        }
        if let Some(value) = &state.value {
            let shown: String = value.chars().take(40).collect();
            readback.push(format!("value={shown:?}"));
        }
    }
    if readback.is_empty() {
        readback.push(if text_write {
            "this platform cannot read the field's text back".to_string()
        } else {
            "no readable state on this control".to_string()
        });
    }
    let witness = report.witness(false);
    format!(
        "; effect={} disposition={:?} ({})",
        report.effect.as_str(),
        witness.disposition,
        readback.join(" ")
    )
}

/// What a focused control reported about its own text, or nothing at all when
/// the platform or the control would not say.
pub(super) fn read_focused_value() -> Option<String> {
    cua_engine_access::focused_element()
        .ok()
        .flatten()
        .map(|node| node.value)
        .filter(|value| !value.is_empty())
}

/// Judge a keystroke burst by what the control holds afterwards, not by how many
/// characters the sender believes it transmitted.
///
/// `unchanged` is the case this exists for: the send succeeded, the report said
/// so, and the field still holds what it held before. Comparing the two reads
/// rather than looking for the typed text keeps masked fields, completion lists
/// and caret-in-the-middle edits from being called `changed` just because
/// something moved.
pub(super) fn typed_effect(before: Option<&str>, after: Option<&str>) -> Effect {
    match (before, after) {
        (Some(previous), Some(current)) if previous == current => Effect::Unchanged,
        (Some(_), Some(_)) => Effect::Changed,
        _ => Effect::Unverifiable,
    }
}

pub(super) fn type_note(chars: usize, effect: Effect, after: Option<&str>) -> String {
    let detail = match (effect, after) {
        (Effect::Changed, Some(value)) => {
            let chars: Vec<char> = value.chars().collect();
            let shown: String = if chars.len() > 24 {
                chars[chars.len() - 24..].iter().collect()
            } else {
                chars.iter().collect()
            };
            if shown.chars().count() < chars.len() {
                format!("field now reads …{shown}")
            } else {
                format!("field now reads {shown}")
            }
        }
        (Effect::Changed, None) => "the field's text differs from before".to_string(),
        (Effect::Unchanged, _) => "the focused field still reads exactly as before".to_string(),
        (Effect::Unverifiable, _) => "no readable text at the keyboard focus".to_string(),
    };
    format!("typed {chars} chars; effect={} ({detail})", effect.as_str())
}

/// Where a window-relative offset actually lands, or why it is refused.
///
/// `window_input` documents that its `x`/`y` aim inside the named window, and the
/// numbers come from the model. Without a containment check an offset is a click
/// anywhere on the desktop -- while the answer still reports the window it was
/// "aimed at". Arithmetic stays in i64 because `as i32` would wrap a huge value
/// straight back into the window's own neighbourhood, which is the failure this
/// prevents rather than the one it looks like.
pub(super) fn window_relative_point(
    window: &cua_io::WindowInfo,
    x: Option<i64>,
    y: Option<i64>,
) -> std::result::Result<Option<(i32, i32)>, Value> {
    let (x, y) = match (x, y) {
        (None, None) => return Ok(None),
        (Some(_), None) | (None, Some(_)) => {
            return Err(tool_err(json!({
                "ok": false,
                "error": {
                    "code": "half_a_point",
                    "message": "window-relative input needs both x and y; one alone is not a point",
                    "retry": true,
                }
            })));
        }
        (Some(x), Some(y)) => (x, y),
    };
    if x < 0 || y < 0 || x >= window.width as i64 || y >= window.height as i64 {
        return Err(tool_err(json!({
            "ok": false,
            "error": {
                "code": "offset_outside_window",
                "message": format!(
                    "window-relative point ({x},{y}) is outside {} {:?} ({}x{}); this tool never clicks outside the window it names",
                    window.app, window.title, window.width, window.height
                ),
                "window": {
                    "x": window.x,
                    "y": window.y,
                    "width": window.width,
                    "height": window.height,
                },
                "hint": "aim inside the window, or use click with absolute screen pixels knowingly",
                "retry": true,
            }
        })));
    }
    let absolute_x = window.x as i64 + x;
    let absolute_y = window.y as i64 + y;
    match (i32::try_from(absolute_x), i32::try_from(absolute_y)) {
        (Ok(px), Ok(py)) => Ok(Some((px, py))),
        _ => Err(tool_err(format!(
            "window-relative point ({x},{y}) resolves to ({absolute_x},{absolute_y}), outside the coordinate range this desktop can address"
        ))),
    }
}

/// The centre of a control rectangle, or `None` when the rectangle is degenerate.
///
/// A toolkit answers `(0,0,0,0)` for a control it has never laid out, and the
/// "centre" of that is the top-left pixel of the screen. Every fallback click goes
/// through here so the check cannot be forgotten by the next call site.
pub(super) fn control_center(rect: (i32, i32, i32, i32)) -> Option<(i32, i32)> {
    let (x, y, w, h) = rect;
    (w > 0 && h > 0).then(|| (x + w / 2, y + h / 2))
}

/// What to print when the HTTP endpoint will accept callers it cannot authenticate.
///
/// Refusing to bind was loud; passing the `CUA_HUB_ALLOW_REMOTE=1` opt-in was not,
/// so an operator who set it for a quick test never learned that the open port is an
/// unauthenticated remote-control desk for this machine -- `run_task` with the code
/// engine included.
pub(super) fn unauthenticated_remote_notice(
    bind: &str,
    local: bool,
    token: &Option<String>,
) -> Option<String> {
    if local || token.is_some() {
        return None;
    }
    Some(format!(
        "\n==================================================================\n\
         SECURITY: MCP HTTP is listening on {bind} with NO authentication.\n\
         Anyone who can reach this port can drive this desktop -- screenshot,\n\
         click, type, and run_task (which can execute commands on this machine).\n\
         Set CUA_HUB_MCP_TOKEN to require a bearer token, or bind to 127.0.0.1\n\
         and front it with your own authenticated proxy. You opted in with\n\
         CUA_HUB_ALLOW_REMOTE=1; unset it to make a non-loopback bind refuse.\n\
         ==================================================================\n"
    ))
}

pub(super) fn required_str(args: &Value, key: &str) -> std::result::Result<String, Value> {
    args[key]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| tool_err(format!("missing string argument `{key}`")))
}

/// The control a name-addressed tool means: a `target` object, or the `name`
/// shorthand every caller already used.
///
/// Both at once is refused. That pair is the double address whose silent
/// resolution this stage exists to remove -- one of the two would have to win,
/// and the caller would never learn which.
pub(super) fn target_arg(
    args: &Value,
) -> std::result::Result<cua_engine_access::target::Target, Value> {
    let target = args.get("target").filter(|t| !t.is_null());
    let name = args.get("name").filter(|n| !n.is_null());
    match (target, name) {
        (Some(target), None) => serde_json::from_value(target.clone()).map_err(|e| {
            tool_err(format!(
                "invalid `target`: {e}. It takes name (substring, `re:` pattern, or `id:<AutomationId>`), and optionally role, nth (0-based), container"
            ))
        }),
        (None, Some(name)) => name
            .as_str()
            .map(cua_engine_access::target::Target::by_name)
            .ok_or_else(|| tool_err("`name` must be a string")),
        (Some(_), Some(_)) => Err(tool_err(
            "give either `target` or `name`, not both: two addresses for one control is the ambiguity this tool refuses",
        )),
        (None, None) => Err(tool_err(
            "missing `target`: {\"name\": \"...\", optional role/nth/container}; the `name` shorthand still works for a bare name",
        )),
    }
}

pub(super) fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Metadata that lets a caller (or a later action) place this image back on the
/// desktop. The image and the rectangle come from the same call, so the
/// coordinate space is self-describing rather than something the model has to
/// reconstruct from DPI.
pub(super) fn window_capture_meta(cap: &cua_io::WindowCapture) -> Value {
    let mut meta = json!({
        "id": cap.info.id,
        "pid": cap.info.pid,
        "app": cap.info.app,
        "title": cap.info.title,
        "origin": { "x": cap.info.x, "y": cap.info.y },
        "window_size": { "width": cap.info.width, "height": cap.info.height },
        "model_size": {
            "width": cap.frame.observation.width,
            "height": cap.frame.observation.height
        },
        "physical": { "width": cap.frame.physical.0, "height": cap.frame.physical.1 },
        "image_scale": cap.frame.scale,
        "dpi": cap.frame.dpi,
        "source": format!("{:?}", cap.source),
        "hash": cap.hash,
        "mapping": "screen = origin + image * image_scale",
    });
    // When the compositor backend was tried and refused, say which stage refused:
    // `source` alone tells the caller a fallback happened, not why or what to fix.
    if let Some(stage) = &cap.backend_error {
        meta["backend_error"] = json!({ "backend": "GraphicsCapture", "stage": stage });
    }
    meta
}

/// Result of resolving a window selector against the live window list.
pub(super) enum WindowPick<'a> {
    One(&'a cua_io::WindowInfo),
    None,
    Many(Vec<&'a cua_io::WindowInfo>),
}

/// Exact title/app matches win over substrings; a selector never guesses when
/// it matches more than one window.
pub(super) fn pick_window<'a>(windows: &'a [cua_io::WindowInfo], selector: &str) -> WindowPick<'a> {
    let exact: Vec<&cua_io::WindowInfo> = windows
        .iter()
        .filter(|w| w.title.eq_ignore_ascii_case(selector) || w.app.eq_ignore_ascii_case(selector))
        .collect();
    if exact.len() == 1 {
        return WindowPick::One(exact[0]);
    }
    if exact.len() > 1 {
        return WindowPick::Many(exact);
    }
    let needle = selector.to_lowercase();
    let fuzzy: Vec<&cua_io::WindowInfo> = windows
        .iter()
        .filter(|w| {
            w.title.to_lowercase().contains(&needle) || w.app.to_lowercase().contains(&needle)
        })
        .collect();
    match fuzzy.len() {
        0 => WindowPick::None,
        1 => WindowPick::One(fuzzy[0]),
        _ => WindowPick::Many(fuzzy),
    }
}

pub(super) fn window_brief(w: &cua_io::WindowInfo) -> Value {
    json!({
        "id": w.id,
        "pid": w.pid,
        "app": cua_core::security::sanitize_untrusted_line(&w.app),
        "title": cua_core::security::sanitize_untrusted_line(&w.title),
        "x": w.x,
        "y": w.y,
        "width": w.width,
        "height": w.height,
        "minimized": w.minimized,
        "focused": w.focused,
    })
}

pub(super) fn enforce_window_action_policy(
    w: &cua_io::WindowInfo,
    kind: cua_core::security::AppActionKind,
) -> Result<(), Value> {
    if let Err(e) = cua_core::security::HostGuard::verify_target(w.pid, &w.app, &w.title) {
        return Err(tool_err(e));
    }
    if let Err(e) = cua_core::security::AppApprovalStore::open_default()
        .enforce_app_action(&w.app, &w.title, kind)
    {
        return Err(tool_err(e));
    }
    Ok(())
}

pub(super) fn window_arg_id(value: &Value) -> Option<u32> {
    if let Some(id) = value.as_u64() {
        return u32::try_from(id).ok();
    }
    if let Some(id) = value.as_str() {
        return id.parse::<u32>().ok();
    }
    let id = value.get("id")?;
    if let Some(id) = id.as_u64() {
        return u32::try_from(id).ok();
    }
    id.as_str()?.parse::<u32>().ok()
}

/// How many same-process popups (menus, dialogs, tooltips) an observation also
/// watches. A popup is its own window, so watching only the target window
/// reports "nothing changed" when a menu opens.
pub(super) const MAX_RELATED: usize = 3;

/// Node budget for one popup's tree. Popups are small; the cap only protects
/// against a pathological owner that spawns a huge owned window.
pub(super) const MAX_POPUP_NODES: usize = 120;

/// True when a popup's area is already represented in the observed tree, i.e.
/// one node covers at least 60% of it. Menus and their shadows come back as
/// separate HWNDs a few pixels larger than the UIA node for the same content,
/// so exact rectangle equality is not enough to avoid duplicating them.
pub(super) fn covered_by(nodes: &[(i32, i32, i32, i32)], popup: (i32, i32, i32, i32)) -> bool {
    let (px, py, pw, ph) = popup;
    let area = pw as i64 * ph as i64;
    if area <= 0 {
        return true;
    }
    nodes.iter().any(|(x, y, w, h)| {
        let left = (*x).max(px);
        let top = (*y).max(py);
        let right = (*x + *w).min(px + pw);
        let bottom = (*y + *h).min(py + ph);
        if right <= left || bottom <= top {
            return false;
        }
        (right - left) as i64 * (bottom - top) as i64 * 10 >= area * 6
    })
}

/// True when a popup summary is worth surfacing as the top-level `active_dialog`
/// (it has action buttons, or is focused and carries body text). Risk flags live
/// inside the summary itself so high-risk dialogs are never hidden from the model.
pub(super) fn is_actionable_dialog_summary(
    summary: &super::dialog_guard::DialogSummary,
    focused: bool,
) -> bool {
    !summary.buttons.is_empty() || (focused && !summary.body.is_empty())
}

/// Combined hash of a window and the popups its process currently owns.
pub(super) fn window_state_hash(window: &cua_io::WindowInfo) -> std::result::Result<u64, Value> {
    let cap = cua_io::capture_window(&window.id.to_string(), 640, 60).map_err(tool_err)?;
    let mut composite = cap.hash;
    if let Ok(related) = cua_io::related_windows(window.pid, window.id, MAX_RELATED) {
        for rel in related {
            if let Ok(rel_cap) = cua_io::capture_window(&rel.id.to_string(), 640, 60) {
                composite = composite.wrapping_mul(31).wrapping_add(rel_cap.hash);
            }
        }
    }
    Ok(composite)
}

/// Pure structural hash of a window and its related popups (zero screenshots).
/// Used by high-frequency non-visual settle probes (15ms early-exit polling).
pub(super) fn window_structural_hash_with_related(
    window: &cua_io::WindowInfo,
    related: &[cua_io::WindowInfo],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    window.id.hash(&mut hasher);
    window.title.hash(&mut hasher);
    window.x.hash(&mut hasher);
    window.y.hash(&mut hasher);
    window.width.hash(&mut hasher);
    window.height.hash(&mut hasher);
    window.focused.hash(&mut hasher);
    let mut rel_ids: Vec<(u32, &str, i32, i32, u32, u32)> = related
        .iter()
        .map(|r| (r.id, r.title.as_str(), r.x, r.y, r.width, r.height))
        .collect();
    rel_ids.sort_unstable_by_key(|(id, ..)| *id);
    rel_ids.hash(&mut hasher);
    hasher.finish()
}

/// Zero-screenshot structural hash of `window` plus its live related popups.
#[allow(dead_code)]
pub(super) fn window_structural_hash(window: &cua_io::WindowInfo) -> u64 {
    let related = cua_io::related_windows(window.pid, window.id, MAX_RELATED).unwrap_or_default();
    window_structural_hash_with_related(window, &related)
}

/// Result of attempting to snapshot a window's accessibility tree with a
/// single automatic recovery (rebuild client / reset wedged cooldown + refocus
/// window) when the initial read returns an error or an empty node list.
#[derive(Debug)]
pub(super) enum SnapshotAttempt {
    Available {
        snapshot: cua_engine_access::UiSnapshot,
        retried: bool,
    },
    CoordinateOnly {
        retried: bool,
        reason: String,
        /// Batch #54: a 0-node snapshot can still carry a ledger (the frozen
        /// window's root answered nothing else). Dropping it here made
        /// window_state's degraded form the ONE place a caller could see
        /// "tree unavailable" without learning what went unread — the exact
        /// inconsistency the innoforge real-machine audit flagged.
        unreadable: Vec<cua_engine_access::Unreadable>,
    },
}

pub(super) fn snapshot_with_retry<F, R>(mut fetch: F, mut recover: R) -> SnapshotAttempt
where
    F: FnMut() -> cua_core::Result<cua_engine_access::UiSnapshot>,
    R: FnMut(),
{
    let mut first_unreadable = Vec::new();
    let first_reason = match fetch() {
        Ok(snap) if !snap.nodes.is_empty() => {
            return SnapshotAttempt::Available {
                snapshot: snap,
                retried: false,
            };
        }
        Ok(snap) => {
            first_unreadable = snap.unreadable;
            "accessibility snapshot returned 0 nodes".to_string()
        }
        Err(e) => e.to_string(),
    };

    recover();

    match fetch() {
        Ok(snap) if !snap.nodes.is_empty() => SnapshotAttempt::Available {
            snapshot: snap,
            retried: true,
        },
        Ok(snap) => SnapshotAttempt::CoordinateOnly {
            retried: true,
            reason: format!("{first_reason}; retry also returned 0 nodes"),
            // The retry's ledger is the live one; fall back to the first
            // attempt's when the retry came back ledger-less.
            unreadable: if snap.unreadable.is_empty() {
                first_unreadable
            } else {
                snap.unreadable
            },
        },
        Err(e) => SnapshotAttempt::CoordinateOnly {
            retried: true,
            reason: format!("{first_reason}; retry failed: {e}"),
            unreadable: Vec::new(),
        },
    }
}

pub(super) fn coordinate_only_accessibility(
    retried: bool,
    reason: &str,
    unreadable: &[cua_engine_access::Unreadable],
) -> Value {
    let notice = if retried {
        format!(
            "accessibility tree unavailable after 1 retry (rebuilt client and refocused window: {reason}); degraded to coordinate-only mode"
        )
    } else {
        format!("accessibility tree disabled ({reason}); operating in coordinate-only mode")
    };
    let mut out = json!({
        "mode": "coordinate-only",
        "available": false,
        "retried": retried,
        "node_count": 0,
        "reason": reason,
        "notice": notice,
    });
    // Same ledger contract as accessibility_tree (PR #28): seeing this list
    // means "here is exactly what went unread", never "the tree is complete".
    if !unreadable.is_empty() {
        if let Some(map) = out.as_object_mut() {
            map.insert(
                "unreadable".into(),
                json!(unreadable
                    .iter()
                    .map(|u| {
                        json!({
                            "bus": u.bus,
                            "path": u.path,
                            "reason": u.reason,
                        })
                    })
                    .collect::<Vec<_>>()),
            );
        }
    }
    out
}

pub(super) fn related_title_summaries(related: &[cua_io::WindowInfo]) -> Vec<Value> {
    related
        .iter()
        .map(|rel| {
            json!({
                "id": rel.id,
                "title": rel.title,
            })
        })
        .collect()
}

pub(super) fn append_related_titles_only(
    mut tree: String,
    related: &[cua_io::WindowInfo],
) -> String {
    for rel in related {
        if !tree.is_empty() && !tree.ends_with('\n') {
            tree.push('\n');
        }
        tree.push_str(&format!("# related window {} \"{}\"\n", rel.id, rel.title));
    }
    tree
}

/// Default pixel padding around a target rectangle when cropping an
/// `unverifiable` verification screenshot.
pub(super) const TARGET_CROP_MARGIN_PX: i32 = 48;

/// Lightweight O(1) structural witness of a window's foreground and popup set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct WindowWitness {
    pub foreground_id: Option<u32>,
    pub related_ids: Vec<u32>,
}

pub(super) fn capture_window_witness(window_id: Option<u32>) -> WindowWitness {
    let windows = cua_io::list_windows(None, false).unwrap_or_default();
    let foreground_id = windows.iter().find(|w| w.focused).map(|w| w.id);
    let mut related_ids = if let Some(wid) = window_id {
        if let Some(win) = windows.iter().find(|w| w.id == wid) {
            cua_io::related_windows(win.pid, wid, 8)
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.id)
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    related_ids.sort_unstable();
    WindowWitness {
        foreground_id,
        related_ids,
    }
}

pub(super) fn window_witness_changed(before: &WindowWitness, after: &WindowWitness) -> bool {
    before.foreground_id != after.foreground_id || before.related_ids != after.related_ids
}

/// Only `Effect::Unverifiable` with explicit `verify_crop: true` warrants a
/// verification screenshot; default (`verify_crop: false`) avoids the implicit
/// 80-150ms fullscreen capture tax on routine button invokes.
pub(super) fn should_capture_verification_crop(
    effect: cua_engine_access::Effect,
    verify_crop: bool,
) -> bool {
    verify_crop && matches!(effect, cua_engine_access::Effect::Unverifiable)
}

/// Compute a small bounding box around `target_rect` (in physical screen pixels)
/// within a captured surface at `screen_origin` of size `screen_size`. Never
/// returns a full-screen region when the target is a control.
pub(super) fn compute_target_crop_bounds(
    screen_origin: (i32, i32),
    screen_size: (u32, u32),
    target_rect: (i32, i32, i32, i32),
    margin: i32,
) -> Option<(u32, u32, u32, u32)> {
    let (tx, ty, tw, th) = target_rect;
    if tw <= 0 || th <= 0 || screen_size.0 == 0 || screen_size.1 == 0 {
        return None;
    }
    let rel_x = tx - screen_origin.0;
    let rel_y = ty - screen_origin.1;
    let pad = margin.max(0);
    let left = (rel_x - pad).clamp(0, screen_size.0 as i32);
    let top = (rel_y - pad).clamp(0, screen_size.1 as i32);
    let right = (rel_x + tw + pad).clamp(0, screen_size.0 as i32);
    let bottom = (rel_y + th + pad).clamp(0, screen_size.1 as i32);
    if right <= left || bottom <= top {
        return None;
    }
    Some((
        left as u32,
        top as u32,
        (right - left) as u32,
        (bottom - top) as u32,
    ))
}

/// Extract a sub-rectangle `(cx, cy, cw, ch)` from an RGBA8 image buffer.
pub(super) fn crop_rgba_region(
    rgba: &[u8],
    img_w: u32,
    img_h: u32,
    crop: (u32, u32, u32, u32),
) -> Option<Vec<u8>> {
    let (cx, cy, cw, ch) = crop;
    if cw == 0
        || ch == 0
        || cx.checked_add(cw)? > img_w
        || cy.checked_add(ch)? > img_h
        || rgba.len() < (img_w as usize) * (img_h as usize) * 4
    {
        return None;
    }
    let mut out = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
    let stride = (img_w as usize) * 4;
    let row_bytes = (cw as usize) * 4;
    for row in 0..ch {
        let start = ((cy + row) as usize) * stride + (cx as usize) * 4;
        out.extend_from_slice(&rgba[start..start + row_bytes]);
    }
    Some(out)
}

pub(super) fn crc32_png(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

pub(super) fn adler32_zlib(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

pub(super) fn write_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let crc = crc32_png(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode a small RGBA8 buffer as a valid PNG image using stored deflate blocks.
pub(super) fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw_scanlines = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    let row_bytes = (width as usize) * 4;
    for y in 0..(height as usize) {
        raw_scanlines.push(0u8); // filter type 0 (None)
        let start = y * row_bytes;
        raw_scanlines.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.extend_from_slice(&[0x78, 0x01]); // zlib header (CM=8, CINFO=7, no preset dict)
    let chunks: Vec<&[u8]> = if raw_scanlines.is_empty() {
        vec![&[][..]]
    } else {
        raw_scanlines.chunks(65_535).collect()
    };
    for (idx, block) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32_zlib(&raw_scanlines).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Build the MCP tool response for an accessibility action report:
/// - Default (`verify_crop: false`): returns text only (zero screenshot tax).
/// - When `verify_crop: true` and `Effect::Unverifiable`: captures ONLY a small
///   cropped neighborhood around the target control (preferring target window
///   capture over fullscreen `capture_primary()`).
pub(super) fn action_outcome_with_verification_crop(
    message: String,
    report: &cua_engine_access::ActionReport,
) -> Value {
    action_outcome_with_options(message, report, None, false)
}

pub(super) fn action_outcome_with_options(
    message: String,
    report: &cua_engine_access::ActionReport,
    target_window: Option<u32>,
    verify_crop: bool,
) -> Value {
    let target_name = if report.node.name.trim().is_empty() {
        report.node.control_type.as_str()
    } else {
        report.node.name.trim()
    };
    let short_name: String = target_name.chars().take(14).collect();
    cua_io::supervise::notify_uia_action(
        &format!("控件: {short_name}"),
        control_center(report.node.rect),
        cua_io::control::RippleKind::UiaInvoke,
    );
    if !should_capture_verification_crop(report.effect, verify_crop) {
        return tool_ok(message);
    }
    let captured = target_window
        .and_then(|wid| cua_io::capture_window(&wid.to_string(), 1920, 90).ok())
        .and_then(|wc| {
            let rgba = image::load_from_memory(&wc.frame.observation.image)
                .ok()?
                .to_rgba8();
            let (w, h) = rgba.dimensions();
            Some(((wc.info.x, wc.info.y), w, h, rgba.into_raw()))
        })
        .or_else(|| {
            cua_io::capture_primary()
                .ok()
                .map(|s| (s.origin, s.width, s.height, s.image.into_raw()))
        });
    if let Some((origin, width, height, raw)) = captured {
        if let Some(crop) = compute_target_crop_bounds(
            origin,
            (width, height),
            report.node.rect,
            TARGET_CROP_MARGIN_PX,
        ) {
            if let Some(cropped_rgba) = crop_rgba_region(&raw, width, height, crop) {
                let png = encode_rgba_png(crop.2, crop.3, &cropped_rgba);
                let crop_meta = json!({
                    "text": message,
                    "effect": "unverifiable",
                    "verification_crop": {
                        "x": origin.0 + crop.0 as i32,
                        "y": origin.1 + crop.1 as i32,
                        "width": crop.2,
                        "height": crop.3,
                        "full_screen": false,
                    }
                });
                return tool_ok(json!([
                    {
                        "type": "image",
                        "data": encode_base64(&png),
                        "mimeType": "image/png",
                    },
                    {
                        "type": "text",
                        "text": crop_meta.to_string(),
                    }
                ]));
            }
        }
    }
    tool_ok(message)
}

/// An index or pixel that came from an observation the server no longer holds,
/// or that does not exist in it. Treated as retryable but never silently
/// re-resolved: the caller must re-observe and choose again.
pub(super) fn stale_err(message: impl std::fmt::Display) -> Value {
    tool_err(json!({
        "ok": false,
        "error": {
            "code": "stale_observation",
            "message": message.to_string(),
            "refetch": true,
            "retry": true,
        }
    }))
}

pub(super) fn target_error(
    code: &str,
    message: impl std::fmt::Display,
    candidates: &[&cua_io::WindowInfo],
    refetch: bool,
) -> Value {
    let candidates: Vec<Value> = candidates.iter().take(8).map(|w| window_brief(w)).collect();
    let payload = json!({
        "ok": false,
        "error": {
            "code": code,
            "message": message.to_string(),
            "refetch": refetch,
            "retry": false,
            "candidates": candidates,
        }
    });
    tool_err(payload)
}

static STEP_RESOLVE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Reset the per-step control/window resolution timer accumulator (`UPG-09`).
pub(super) fn reset_step_resolve_ms() {
    STEP_RESOLVE_US.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// Take the accumulated control/window resolution time in milliseconds for the
/// current step (`UPG-09`).
pub(super) fn take_step_resolve_ms() -> u64 {
    STEP_RESOLVE_US.swap(0, std::sync::atomic::Ordering::Relaxed) / 1_000
}

struct ResolveTimer(std::time::Instant);

impl ResolveTimer {
    fn start() -> Self {
        Self(std::time::Instant::now())
    }
}

impl Drop for ResolveTimer {
    fn drop(&mut self) {
        let elapsed_us = self.0.elapsed().as_micros().min(u64::MAX as u128) as u64;
        STEP_RESOLVE_US.fetch_add(elapsed_us, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Accept a window id (number or numeric string), a `{app,id}` object, or a
/// title/app selector. A selector must match exactly one window; otherwise the
/// error carries candidates instead of silently typing into an unrelated app.
pub(super) fn resolve_window_arg(value: &Value) -> std::result::Result<cua_io::WindowInfo, Value> {
    let _resolve_timer = ResolveTimer::start();
    let windows = cua_io::list_windows(None, true).map_err(tool_err)?;

    if let Some(id) = window_arg_id(value) {
        let Some(found) = windows.iter().find(|w| w.id == id) else {
            let all: Vec<&cua_io::WindowInfo> = windows.iter().collect();
            return Err(target_error(
                "target_not_found",
                format!("window id {id} is no longer available"),
                &all,
                true,
            ));
        };
        if let Some(app) = value.get("app").and_then(Value::as_str) {
            if !app.trim().is_empty()
                && !found.app.eq_ignore_ascii_case(app)
                && !found.title.eq_ignore_ascii_case(app)
            {
                return Err(target_error(
                    "target_mismatch",
                    format!("window id {id} belongs to `{}`, not `{app}`", found.app),
                    &[found],
                    false,
                ));
            }
        }
        return Ok(found.clone());
    }

    let Some(selector) = value.as_str() else {
        return Err(tool_err(
            "`window` must be a window id, a title/app selector, or {app,id}",
        ));
    };
    if selector.trim().is_empty() {
        return Err(tool_err("`window` selector is empty"));
    }
    match pick_window(&windows, selector) {
        WindowPick::One(window) => Ok(window.clone()),
        WindowPick::None => {
            let all: Vec<&cua_io::WindowInfo> = windows.iter().collect();
            Err(target_error(
                "target_not_found",
                format!("no window matches `{selector}`"),
                &all,
                true,
            ))
        }
        WindowPick::Many(matches) => Err(target_error(
            "target_ambiguous",
            format!("`{selector}` matches {} windows", matches.len()),
            &matches,
            false,
        )),
    }
}

/// Turn an indexed accessibility node back into a selector understood by
/// `invoke` / `set_value`. AutomationId wins because names are often dynamic.
pub(super) fn selector_for_node(node: &cua_engine_access::UiNode) -> Option<String> {
    if !node.automation_id.is_empty() {
        Some(format!("id:{}", node.automation_id))
    } else if !node.name.is_empty() {
        Some(node.name.clone())
    } else {
        None
    }
}

/// An indexed node resolved against the observation it was read from.
pub(super) struct ResolvedNode {
    pub(super) node: cua_engine_access::UiNode,
    /// The window the node lives in. Differs from the observed window for nodes
    /// that came from a popup's tree.
    pub(super) node_window: Option<u32>,
    /// The window to activate before acting, if any. Activating the owner of an
    /// open menu dismisses the menu, so popup nodes carry `None` here.
    pub(super) focus_window: Option<u32>,
    /// True when the pre-action foreground check already verified (or refocused
    /// and re-resolved) `focus_window`.
    pub(super) already_focused: bool,
}

/// Outcome of verifying that the target window still owns the foreground before
/// an action executes. If another window stole focus, the target window is
/// refocused and its accessibility tree is re-parsed so the target control's
/// rectangle and state are freshly resolved.
#[derive(Debug, Clone)]
pub(super) struct ForegroundVerification {
    pub(super) node: cua_engine_access::UiNode,
    #[allow(dead_code)]
    pub(super) was_foreground: bool,
    #[allow(dead_code)]
    pub(super) refocused: bool,
    #[allow(dead_code)]
    pub(super) reresolved: bool,
}

/// Re-resolve a previously observed `UiNode` inside a freshly parsed window
/// snapshot after refocusing. Matches by structural signature first, then by
/// `(control_type, automation_id)` or `(control_type, name)`.
pub(super) fn reresolve_node_in_snapshot(
    nodes: &[cua_engine_access::UiNode],
    original: &cua_engine_access::UiNode,
) -> Option<cua_engine_access::UiNode> {
    let found = if !original.signature.is_empty() {
        nodes
            .iter()
            .find(|n| n.signature == original.signature)
            .or_else(|| {
                (!original.automation_id.is_empty()).then(|| {
                    nodes.iter().find(|n| {
                        n.control_type == original.control_type
                            && n.automation_id == original.automation_id
                    })
                })?
            })
            .or_else(|| {
                (!original.name.is_empty()).then(|| {
                    nodes.iter().find(|n| {
                        n.control_type == original.control_type && n.name == original.name
                    })
                })?
            })
    } else if !original.automation_id.is_empty() {
        nodes.iter().find(|n| {
            n.control_type == original.control_type && n.automation_id == original.automation_id
        })
    } else if !original.name.is_empty() {
        nodes
            .iter()
            .find(|n| n.control_type == original.control_type && n.name == original.name)
    } else {
        nodes
            .iter()
            .find(|n| n.index == original.index && n.control_type == original.control_type)
    };
    found.map(|n| {
        let mut updated = n.clone();
        updated.index = original.index;
        updated
    })
}

pub(super) fn ensure_foreground_and_reresolve_with<IsFg, Focus, Snap>(
    window_id: u32,
    node: &cua_engine_access::UiNode,
    mut is_fg: IsFg,
    mut focus: Focus,
    mut snapshot: Snap,
) -> std::result::Result<ForegroundVerification, Value>
where
    IsFg: FnMut(u32) -> bool,
    Focus: FnMut(u32) -> cua_core::Result<()>,
    Snap: FnMut(u32) -> cua_core::Result<cua_engine_access::UiSnapshot>,
{
    if is_fg(window_id) {
        return Ok(ForegroundVerification {
            node: node.clone(),
            was_foreground: true,
            refocused: false,
            reresolved: false,
        });
    }
    focus(window_id).map_err(|e| {
        tool_err(json!({
            "ok": false,
            "error": {
                "code": "focus_failed",
                "message": e.to_string(),
                "retry": true,
            }
        }))
    })?;
    match snapshot(window_id) {
        Ok(fresh) if !fresh.nodes.is_empty() => {
            if let Some(updated) = reresolve_node_in_snapshot(&fresh.nodes, node) {
                Ok(ForegroundVerification {
                    node: updated,
                    was_foreground: false,
                    refocused: true,
                    reresolved: true,
                })
            } else {
                Err(stale_err(format!(
                    "window {window_id} was not in the foreground; after refocusing and re-parsing, control {} {:?} is no longer present — re-run window_state",
                    node.control_type, node.name
                )))
            }
        }
        _ => Ok(ForegroundVerification {
            node: node.clone(),
            was_foreground: false,
            refocused: true,
            reresolved: false,
        }),
    }
}

pub(super) fn ensure_foreground_and_reresolve(
    window_id: u32,
    node: &cua_engine_access::UiNode,
) -> std::result::Result<ForegroundVerification, Value> {
    ensure_foreground_and_reresolve_with(
        window_id,
        node,
        cua_engine_access::is_foreground_window,
        |id| {
            cua_engine_access::focus_window(id)?;
            std::thread::sleep(std::time::Duration::from_millis(60));
            Ok(())
        },
        |id| {
            let (app, title, pid) = cua_io::list_windows(None, true)
                .ok()
                .and_then(|wins| {
                    wins.into_iter()
                        .find(|w| w.id == id)
                        .map(|w| (w.app, w.title, w.pid))
                })
                .unwrap_or_default();
            cua_engine_access::snapshot_window(id, &app, &title, pid, 400, 12)
        },
    )
}

/// Resolve an element index, preferring the observation it was read from so the
/// index cannot drift onto a different control. Falls back to a fresh desktop
/// snapshot only when the caller did not pass an observation at all.
///
/// Before returning a window-owned target, verifies that its window is still in
/// the foreground; if not, refocuses the window and re-resolves the target
/// control from a fresh accessibility snapshot.
pub(super) fn resolve_indexed_node(
    args: &Value,
    index: usize,
    tool: &str,
) -> Result<ResolvedNode, Value> {
    let _resolve_timer = ResolveTimer::start();
    if let Some(id) = args["observation_id"].as_str() {
        let Some(obs) = observations::get(id) else {
            return Err(stale_err(format!(
                "{tool} was given observation `{id}` which is no longer held; re-run window_state"
            )));
        };
        let Some((node, node_window)) = observations::node_at(&obs, index) else {
            return Err(stale_err(format!(
                "observation {id} has no element_index {index}; re-run window_state with include_text"
            )));
        };
        let focus_window = (node_window == obs.window_id).then_some(obs.window_id);
        let background_preferred = args["background_preferred"].as_bool().unwrap_or(false);
        let action_kind = if matches!(tool, "set_value" | "type_text" | "window_input") {
            cua_core::security::AppActionKind::Type
        } else {
            cua_core::security::AppActionKind::Click
        };
        if let Some(win_id) = focus_window {
            if let Ok(wins) = cua_io::list_windows(None, false) {
                if let Some(w) = wins.iter().find(|w| w.id == win_id) {
                    enforce_window_action_policy(w, action_kind)?;
                }
            }
            if background_preferred {
                return Ok(ResolvedNode {
                    node,
                    node_window: Some(node_window),
                    focus_window,
                    already_focused: false,
                });
            }
            let verified = ensure_foreground_and_reresolve(win_id, &node)?;
            return Ok(ResolvedNode {
                node: verified.node,
                node_window: Some(node_window),
                focus_window,
                already_focused: true,
            });
        }
        return Ok(ResolvedNode {
            node,
            node_window: Some(node_window),
            focus_window,
            already_focused: false,
        });
    }
    match cua_engine_access::node_at(index, 400, 8) {
        Ok(Some(node)) => {
            let window = window_arg_id(&args["window"]);
            if let Some(win_id) = window {
                let verified = ensure_foreground_and_reresolve(win_id, &node)?;
                return Ok(ResolvedNode {
                    node: verified.node,
                    node_window: window,
                    focus_window: window,
                    already_focused: true,
                });
            }
            Ok(ResolvedNode {
                node,
                node_window: window,
                focus_window: window,
                already_focused: false,
            })
        }
        Ok(None) => Err(tool_err(format!(
            "no control at index {index}; re-read accessibility_tree or pass observation_id"
        ))),
        Err(e) => Err(tool_err(e)),
    }
}

fn desktop_cache_scope_and_key(
    window_id: Option<u32>,
    control_type: &str,
    name: &str,
) -> (String, String) {
    (
        format!("desktop:win={}", window_id.unwrap_or(0)),
        format!("{control_type}:{name}"),
    )
}

pub(super) fn record_desktop_element_cache(
    window_id: Option<u32>,
    control_type: &str,
    name: &str,
    selector: &str,
) {
    let Some(db) = cua_core::state::global_db() else {
        return;
    };
    if !cua_core::state::is_cacheable_selector_hit(control_type, false, 1) || name.is_empty() {
        return;
    }
    let (scope, elem_key) = desktop_cache_scope_and_key(window_id, control_type, name);
    let _ = db.element_cache_upsert(&scope, &elem_key, selector);
}

pub(super) fn lookup_desktop_element_cache(
    window_id: Option<u32>,
    control_type: &str,
    name: &str,
) -> Option<String> {
    let db = cua_core::state::global_db()?;
    if name.is_empty() {
        return None;
    }
    let (scope, elem_key) = desktop_cache_scope_and_key(window_id, control_type, name);
    db.element_cache_get(&scope, &elem_key).ok().flatten()
}

pub(super) async fn handle_desktop_tool(name: &str, args: &Value) -> Value {
    match name {
        "capture_screen" => match cua_io::observe_fast(1280, 75) {
            Ok(frame) => {
                use base64::Engine as _;
                let data =
                    base64::engine::general_purpose::STANDARD.encode(&frame.observation.image);
                tool_ok(json!([
                    { "type": "image", "data": data, "mimeType": frame.observation.media_type },
                    { "type": "text", "text": format!(
                        "{}x{} (physical {}x{})",
                        frame.observation.width, frame.observation.height,
                        frame.physical.0, frame.physical.1
                    ) }
                ]))
            }
            Err(e) => tool_err(e),
        },
        "list_windows" => {
            let query = args["query"].as_str().or_else(|| args["filter"].as_str());
            let include_minimized = args["include_minimized"].as_bool().unwrap_or(false);
            match cua_io::list_windows(query, include_minimized) {
                Ok(windows) => tool_ok(json!({
                    "count": windows.len(),
                    "windows": windows
                        .iter()
                        .map(|w| json!({
                            "id": w.id,
                            "pid": w.pid,
                            "app": w.app,
                            "title": w.title,
                            "x": w.x,
                            "y": w.y,
                            "width": w.width,
                            "height": w.height,
                            "minimized": w.minimized,
                            "focused": w.focused,
                        }))
                        .collect::<Vec<_>>()
                })),
                Err(e) => tool_err(e),
            }
        }
        "list_apps" => {
            let filter = args["filter"]
                .as_str()
                .or_else(|| args["query"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            let include_all = args["include_all"]
                .as_bool()
                .unwrap_or_else(|| filter.is_some());
            match cua_io::list_apps(include_all) {
                Ok(mut apps) => {
                    if let Some(ref f) = filter {
                        apps.retain(|a| {
                            a.display_name.to_lowercase().contains(f)
                                || a.id.to_lowercase().contains(f)
                                || a.windows.iter().any(|w| w.title.to_lowercase().contains(f))
                        });
                    }
                    tool_ok(json!({
                        "count": apps.len(),
                        "include_all": include_all,
                        "apps": apps.iter().map(|a| json!({
                            "id": a.id,
                            "display_name": a.display_name,
                            "pid": a.pid,
                            "running": a.running,
                            "source": if a.source == cua_io::AppSource::Running { "running" } else { "start_menu" },
                            "windows": a.windows.iter().map(|w| json!({
                                "id": w.id,
                                "title": w.title,
                                "minimized": w.minimized,
                                "focused": w.focused,
                            })).collect::<Vec<_>>(),
                        })).collect::<Vec<_>>(),
                    }))
                }
                Err(e) => tool_err(e),
            }
        }
        "launch_app" => {
            let app = match required_str(args, "app") {
                Ok(v) => v,
                Err(e) => return e,
            };
            if cua_core::security::is_forbidden_app(&app, "") {
                return tool_err(format!(
                    "blocked launching `{app}`: matches FORBIDDEN_APPS security blocklist"
                ));
            }
            let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(20_000);
            match cua_io::launch_app(&app, timeout_ms) {
                Ok(outcome) => tool_ok(json!({
                    "ok": true,
                    "launched": !outcome.already_running,
                    "already_running": outcome.already_running,
                    "app": outcome.id,
                    "display_name": outcome.display_name,
                    "pid": outcome.pid,
                    "matched_by": outcome.matched_by,
                    "ready": outcome.ready,
                    "windows": outcome.windows.iter().map(|w| json!({
                        "id": w.id,
                        "title": w.title,
                        "minimized": w.minimized,
                        "focused": w.focused,
                    })).collect::<Vec<_>>(),
                    "usage": if outcome.ready {
                        "observe one of these windows with window_state before acting"
                    } else {
                        "no window appeared within the timeout; run list_windows before retrying, and do not launch the same app again"
                    },
                })),
                Err(e) => {
                    if matches!(e, cua_core::Error::Unsupported(_)) {
                        tool_err(json!({
                            "ok": false,
                            "error": {
                                "code": "unsupported",
                                "message": e.to_string(),
                                "hint": "launch_app is only implemented on Windows; start the application externally and use list_windows / window_state instead",
                                "retry": false,
                            }
                        }))
                    } else {
                        tool_err(e)
                    }
                }
            }
        }
        "capture_window" => {
            let selector = match required_str(args, "window") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let max_edge = args["max_edge"].as_u64().unwrap_or(1280) as u32;
            let quality = args["quality"].as_u64().unwrap_or(75) as u8;
            match cua_io::capture_window(&selector, max_edge, quality) {
                Ok(cap) => {
                    let meta = window_capture_meta(&cap);
                    tool_ok(json!([
                        { "type": "image", "data": encode_base64(&cap.frame.observation.image), "mimeType": cap.frame.observation.media_type },
                        { "type": "text", "text": meta.to_string() }
                    ]))
                }
                Err(e) => tool_err(e),
            }
        }
        "window_state" => {
            let window = match resolve_window_arg(&args["window"]) {
                Ok(window) => window,
                Err(e) => return e,
            };
            let include_screenshot = args["include_screenshot"].as_bool().unwrap_or(true);
            let include_text = args["include_text"].as_bool().unwrap_or(true);
            let include_related = args["include_related"].as_bool().unwrap_or(false);
            let interactive_only = args["interactive_only"].as_bool().unwrap_or(false);
            let container_filter = args["container"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let disable_diffing = args["disable_diffing"].as_bool().unwrap_or(false);
            let reset_baseline = args["reset_baseline"].as_bool().unwrap_or(false);
            let max_edge = args["max_edge"].as_u64().unwrap_or(1280) as u32;
            let quality = args["quality"].as_u64().unwrap_or(75) as u8;
            let max_nodes = args["max_nodes"].as_u64().unwrap_or(200) as usize;
            let depth = args["depth"].as_u64().unwrap_or(12) as usize;

            let mut content: Vec<Value> = Vec::new();
            let mut hash = None;
            let mut screenshot: Option<Value> = None;
            let mut shots: Vec<observations::Shot> = Vec::new();
            let observation_id = observations::next_id();

            // Menus, tooltips and dialogs are separate windows owned by the same
            // process. By default only their titles are listed; pass
            // include_related=true to expand their full trees and screenshots.
            let related =
                cua_io::related_windows(window.pid, window.id, MAX_RELATED).unwrap_or_default();
            let related_titles = related_title_summaries(&related);

            if include_screenshot {
                match cua_io::capture_window(&window.id.to_string(), max_edge, quality) {
                    Ok(cap) => {
                        let shot_id = format!("{observation_id}:s0");
                        let mut meta = window_capture_meta(&cap);
                        if let Some(map) = meta.as_object_mut() {
                            map.insert("role".into(), json!("target"));
                            map.insert("screenshot_id".into(), json!(shot_id));
                        }
                        shots.push(observations::Shot {
                            id: shot_id,
                            window_id: window.id,
                            role: "target",
                            origin: (cap.info.x, cap.info.y),
                            scale: cap.frame.scale,
                            size: (cap.frame.observation.width, cap.frame.observation.height),
                            hash: cap.hash,
                        });
                        screenshot = Some(meta);
                        content.push(json!({
                            "type": "image",
                            "data": encode_base64(&cap.frame.observation.image),
                            "mimeType": cap.frame.observation.media_type,
                        }));
                        // Each popup image carries its own id and origin: a
                        // coordinate read off a menu is not a coordinate in the
                        // window that owns it.
                        let mut composite = cap.hash;
                        let mut related_meta = Vec::new();
                        if include_related {
                            for (n, rel) in related.iter().enumerate() {
                                if let Ok(rel_cap) =
                                    cua_io::capture_window(&rel.id.to_string(), max_edge, quality)
                                {
                                    let rel_shot_id = format!("{observation_id}:s{}", n + 1);
                                    composite =
                                        composite.wrapping_mul(31).wrapping_add(rel_cap.hash);
                                    let mut meta = window_capture_meta(&rel_cap);
                                    if let Some(map) = meta.as_object_mut() {
                                        map.insert("role".into(), json!("related"));
                                        map.insert("screenshot_id".into(), json!(rel_shot_id));
                                    }
                                    shots.push(observations::Shot {
                                        id: rel_shot_id,
                                        window_id: rel.id,
                                        role: "related",
                                        origin: (rel_cap.info.x, rel_cap.info.y),
                                        scale: rel_cap.frame.scale,
                                        size: (
                                            rel_cap.frame.observation.width,
                                            rel_cap.frame.observation.height,
                                        ),
                                        hash: rel_cap.hash,
                                    });
                                    related_meta.push(meta);
                                    content.push(json!({
                                        "type": "image",
                                        "data": encode_base64(&rel_cap.frame.observation.image),
                                        "mimeType": rel_cap.frame.observation.media_type,
                                    }));
                                }
                            }
                        }
                        if !related_meta.is_empty() {
                            if let Some(map) = screenshot.as_mut().and_then(Value::as_object_mut) {
                                map.insert("related".into(), json!(related_meta));
                            }
                        } else if !related_titles.is_empty() {
                            if let Some(map) = screenshot.as_mut().and_then(Value::as_object_mut) {
                                map.insert("related_titles".into(), json!(related_titles));
                            }
                        }
                        hash = Some(composite);
                    }
                    Err(e) => {
                        // A window that cannot be captured is still describable:
                        // keep going so the accessibility half of the state is
                        // not lost, but say why the image is missing.
                        content.push(json!({
                            "type": "text",
                            "text": json!({ "screenshot_error": e.to_string() }).to_string(),
                        }));
                    }
                }
            }

            let mut nodes: Vec<cua_engine_access::UiNode> = Vec::new();
            let mut node_windows: Vec<u32> = Vec::new();
            let mut active_dialog: Option<super::dialog_guard::DialogSummary> = None;
            let mut accessibility: Value = if include_text {
                match snapshot_with_retry(
                    || {
                        cua_engine_access::snapshot_window(
                            window.id,
                            &window.app,
                            &window.title,
                            window.pid,
                            max_nodes,
                            depth,
                        )
                    },
                    || {
                        cua_engine_access::atspi::reset_wedged();
                        let _ = cua_engine_access::focus_window(window.id);
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    },
                ) {
                    SnapshotAttempt::Available {
                        snapshot: mut snap,
                        retried,
                    } => {
                        // Popups contribute their own tree section when include_related=true.
                        // Even when include_related=false, automatically expand the active
                        // focused modal dialog (at most 1) so the agent sees popup text and
                        // buttons immediately without burning an extra round-trip.
                        let mut related_snaps: Vec<(
                            cua_io::WindowInfo,
                            cua_engine_access::UiSnapshot,
                        )> = Vec::new();
                        let shown: Vec<(i32, i32, i32, i32)> =
                            snap.nodes.iter().map(|n| n.rect).collect();
                        let target_area = window.width as i64 * window.height as i64;
                        let mut uncovered_related: Vec<cua_io::WindowInfo> = Vec::new();
                        let mut auto_expanded_active = false;
                        for rel in &related {
                            if rel.width as i64 * rel.height as i64 > target_area {
                                continue;
                            }
                            let popup = (rel.x, rel.y, rel.width as i32, rel.height as i32);
                            if covered_by(&shown, popup) {
                                // WinForms merges owned dialogs into the owner
                                // window's UIA tree. Skip a duplicate tree
                                // section, but still surface `active_dialog`.
                                if active_dialog.is_none() {
                                    if let Some(summary) =
                                        super::dialog_guard::inspect_popup_window(rel)
                                    {
                                        if is_actionable_dialog_summary(&summary, rel.focused) {
                                            active_dialog = Some(summary);
                                        }
                                    }
                                }
                                continue;
                            }
                            uncovered_related.push(rel.clone());
                            let should_expand = include_related
                                || (!auto_expanded_active
                                    && (rel.focused || !rel.title.trim().is_empty()));
                            if should_expand {
                                if let Ok(rel_snap) = cua_engine_access::snapshot_window(
                                    rel.id,
                                    &rel.app,
                                    &rel.title,
                                    rel.pid,
                                    MAX_POPUP_NODES,
                                    depth,
                                ) {
                                    let summary =
                                        super::dialog_guard::extract_dialog_summary(rel, &rel_snap);
                                    let looks_like_dialog = !summary.buttons.is_empty();
                                    if active_dialog.is_none()
                                        && is_actionable_dialog_summary(&summary, rel.focused)
                                    {
                                        active_dialog = Some(summary);
                                    }
                                    if include_related || looks_like_dialog || rel.focused {
                                        if !include_related {
                                            auto_expanded_active = true;
                                        }
                                        related_snaps.push((rel.clone(), rel_snap));
                                    }
                                }
                            }
                        }
                        if interactive_only || container_filter.is_some() {
                            filter_snapshot(&mut snap, interactive_only, container_filter);
                            for (_, rel_snap) in related_snaps.iter_mut() {
                                filter_snapshot(rel_snap, interactive_only, container_filter);
                            }
                        }
                        let mut parts: Vec<elements::TreePart> =
                            Vec::with_capacity(1 + related_snaps.len());
                        parts.push(elements::TreePart {
                            window_id: window.id,
                            title: window.title.clone(),
                            related: false,
                            snapshot: &mut snap,
                        });
                        for (rel, rel_snap) in related_snaps.iter_mut() {
                            parts.push(elements::TreePart {
                                window_id: rel.id,
                                title: rel.title.clone(),
                                related: true,
                                snapshot: rel_snap,
                            });
                        }
                        let view = elements::observe_group_with_options(
                            window.id,
                            parts,
                            disable_diffing,
                            reset_baseline,
                        );
                        let tree_text = if !include_related && !uncovered_related.is_empty() {
                            append_related_titles_only(view.text, &uncovered_related)
                        } else {
                            view.text
                        };
                        let spill = super::snapshot_spill::maybe_spill_snapshot(
                            &format!("win_{}", window.id),
                            &tree_text,
                        );
                        nodes = snap.nodes.clone();
                        node_windows = vec![window.id; snap.nodes.len()];
                        let mut truncated = snap.truncated;
                        let mut unreadable = snap.unreadable.clone();
                        for (rel, rel_snap) in &related_snaps {
                            nodes.extend(rel_snap.nodes.iter().cloned());
                            node_windows.extend(std::iter::repeat_n(rel.id, rel_snap.nodes.len()));
                            truncated |= rel_snap.truncated;
                            unreadable.extend(rel_snap.unreadable.iter().cloned());
                        }
                        let mut acc = json!({
                            "mode": view.mode.as_str(),
                            "tree": spill.text,
                            "node_count": view.node_count,
                            "changed_lines": view.changed_lines,
                            "truncated": truncated,
                            "retried": retried,
                            "include_related": include_related || auto_expanded_active,
                            "related": related_titles,
                            "notice": view.notice,
                        });
                        if spill.spilled {
                            if let Some(map) = acc.as_object_mut() {
                                map.insert("spilled".into(), json!(true));
                                map.insert(
                                    "snapshot_path".into(),
                                    json!(spill.path.as_ref().map(|p| p.display().to_string())),
                                );
                                map.insert("total_bytes".into(), json!(spill.total_bytes));
                                map.insert("omitted_lines".into(), json!(spill.omitted_lines));
                                map.insert(
                                    "total_interactive".into(),
                                    json!(spill.total_interactive),
                                );
                                map.insert(
                                    "kept_interactive".into(),
                                    json!(spill.kept_interactive),
                                );
                                map.insert(
                                    "preview_mode".into(),
                                    json!("head+tail+priority-controls"),
                                );
                            }
                        }
                        if let Some(note) = cua_engine_access::unreadable_note(&unreadable) {
                            if let Some(map) = acc.as_object_mut() {
                                map.insert("unreadable".to_string(), json!(note.trim_end()));
                            }
                        }
                        let text_ctx =
                            cua_engine_access::text_context(window.id).unwrap_or_default();
                        let selected_lines = snap.selected_lines();
                        if let Some(map) = acc.as_object_mut() {
                            if let Some(selected) = text_ctx.selected_text {
                                map.insert("selected_text".into(), json!(selected));
                            }
                            if let Some(document) = text_ctx.document_text {
                                map.insert("document_text".into(), json!(document));
                            }
                            if !selected_lines.is_empty() {
                                map.insert("selected_elements".into(), json!(selected_lines));
                            }
                        }
                        acc
                    }
                    SnapshotAttempt::CoordinateOnly {
                        retried,
                        reason,
                        unreadable,
                    } => {
                        // Even when a modal popup temporarily blocks the main window's UIA
                        // response, still inspect the active popup so the caller immediately
                        // sees its text and buttons.
                        for rel in related.iter().take(2) {
                            if let Some(summary) = super::dialog_guard::inspect_popup_window(rel) {
                                if !summary.buttons.is_empty() || rel.focused {
                                    active_dialog = Some(summary);
                                    break;
                                }
                            }
                        }
                        coordinate_only_accessibility(retried, &reason, &unreadable)
                    }
                }
            } else {
                coordinate_only_accessibility(false, "include_text=false", &[])
            };
            if let Some(map) = accessibility.as_object_mut() {
                if !map.contains_key("related") && !related_titles.is_empty() {
                    map.insert("related".into(), json!(related_titles));
                }
            }

            // A null `focused_element` has two different meanings: "nothing is
            // focused" (a clean pre-flight) and "this platform cannot tell"
            // (no information at all). Say which one it was.
            let (focused, focus_note) = match cua_engine_access::focused_element() {
                Ok(node) => (node, None),
                Err(e) => (None, Some(e.to_string())),
            };
            let recorded = observations::record(observations::Observation {
                id: observation_id.clone(),
                window_id: window.id,
                hash,
                shots,
                nodes,
                node_windows,
            });
            let observation_id = recorded;

            let include_usage = matches!(
                accessibility["mode"].as_str(),
                Some("full") | Some("baseline_reset") | Some("coordinate-only") | None
            );
            let mut meta = json!({
                "ok": true,
                "observation_id": observation_id,
                "window": window_brief(&window),
                "foreground": window.focused,
                "dpi_scale": cua_io::dpi_scale(),
                "coordinate_space": {
                    "unit": "physical_pixels",
                    "note": "window rects and accessibility.tree (x,y,w,h) are already physical screen pixels; do NOT multiply by dpi_scale again. Prefer element_index with observation_id over manual x/y math.",
                },
                "focused_element": focused.map(|node| json!({
                    "control_type": node.control_type,
                    "name": node.name,
                    "automation_id": node.automation_id,
                    "rect": { "x": node.rect.0, "y": node.rect.1, "w": node.rect.2, "h": node.rect.3 },
                })),
                "accessibility": accessibility,
            });
            if let Some(ref dlg) = active_dialog {
                if let Some(map) = meta.as_object_mut() {
                    map.insert("active_dialog".to_string(), dlg.to_json());
                }
            }
            if include_usage {
                if let Some(map) = meta.as_object_mut() {
                    map.insert(
                        "usage".to_string(),
                        json!("element_index and x/y are only valid with this observation_id. accessibility.tree is a unified diff against your previous observation of this window unless mode is full or baseline_reset: keep the mapping you have, apply the diff, and treat any index on a '-' line as retired. After acting, re-read this window."),
                    );
                }
            }
            if let Some(note) = focus_note {
                if let Some(map) = meta.as_object_mut() {
                    map.insert("focused_element_note".to_string(), json!(note));
                }
            }
            if let Some(shot) = screenshot {
                if let Some(map) = meta.as_object_mut() {
                    map.insert("screenshot".to_string(), shot);
                }
            }
            content.push(json!({ "type": "text", "text": meta.to_string() }));
            tool_ok(content)
        }
        "wait_for_change" => {
            let window = match resolve_window_arg(&args["window"]) {
                Ok(window) => window,
                Err(e) => return e,
            };
            let requested_timeout_ms = args["timeout_ms"].as_u64().unwrap_or(3_000);
            const MAX_WAIT_FOR_CHANGE_TIMEOUT_MS: u64 = 60_000;
            let clamped = requested_timeout_ms > MAX_WAIT_FOR_CHANGE_TIMEOUT_MS;
            let timeout_ms = requested_timeout_ms.min(MAX_WAIT_FOR_CHANGE_TIMEOUT_MS);

            let baseline = match args["observation_id"].as_str().and_then(observations::get) {
                Some(obs) => obs.hash,
                None => None,
            };
            let baseline = match baseline.or(args["hash"].as_u64()) {
                Some(hash) => hash,
                None => match window_state_hash(&window) {
                    Ok(hash) => hash,
                    Err(e) => return e,
                },
            };
            let started = std::time::Instant::now();
            loop {
                let current = match window_state_hash(&window) {
                    Ok(hash) => hash,
                    Err(e) => return e,
                };
                if current != baseline {
                    let mut payload = json!({
                        "ok": true,
                        "changed": true,
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                        "hash": current,
                    });
                    if clamped {
                        payload["clamped"] = json!(true);
                        payload["requested_timeout_ms"] = json!(requested_timeout_ms);
                    }
                    return tool_ok(payload);
                }
                if started.elapsed().as_millis() as u64 >= timeout_ms {
                    let mut payload = json!({
                        "ok": true,
                        "changed": false,
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                        "hash": current,
                    });
                    if clamped {
                        payload["clamped"] = json!(true);
                        payload["requested_timeout_ms"] = json!(requested_timeout_ms);
                    }
                    return tool_ok(payload);
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        "focus_window" => {
            let window = match resolve_window_arg(&args["window"]) {
                Ok(window) => window,
                Err(e) => return e,
            };
            if let Err(e) =
                cua_core::security::HostGuard::verify_target(window.pid, &window.app, &window.title)
            {
                return tool_err(e);
            }
            match cua_engine_access::focus_window(window.id) {
                Ok(()) => {
                    // Re-query live foreground state and fresh window snapshot:
                    // the pre-focus `window` still had `focused: false`, which
                    // produced a self-contradictory response (`foreground: true`
                    // alongside `window.focused: false`).
                    let is_fg = cua_engine_access::is_foreground_window(window.id);
                    let fresh = cua_io::list_windows(None, true)
                        .ok()
                        .and_then(|list| list.into_iter().find(|w| w.id == window.id))
                        .unwrap_or_else(|| window.clone());
                    let mut brief = window_brief(&fresh);
                    brief["focused"] = json!(is_fg);
                    let focus_pt = (
                        fresh.x + (fresh.width as i32 / 2),
                        fresh.y + (fresh.height as i32 / 2).min(36),
                    );
                    cua_io::supervise::notify_uia_action(
                        &format!("聚焦: {}", fresh.app),
                        Some(focus_pt),
                        cua_io::control::RippleKind::UiaInvoke,
                    );
                    let mut out = json!({
                        "ok": true,
                        "foreground": is_fg,
                        "window": brief,
                        "dpi_scale": cua_io::dpi_scale(),
                        "coordinate_space": "physical_pixels",
                    });
                    if !is_fg {
                        out["warning"] = json!(format!(
                            "focus_window returned success but window {} is still NOT the foreground window (Windows foreground lock, an elevated dialog, or another app holds focus). Do not blind-send `key` or `type`; call window_state or click inside the target window first.",
                            window.id
                        ));
                    }
                    tool_ok(out)
                }
                Err(e) => tool_err(json!({
                    "ok": false,
                    "error": {
                        "code": "focus_failed",
                        "message": e.to_string(),
                        "retry": true,
                    }
                })),
            }
        }
        "window_input" => {
            let window = match resolve_window_arg(&args["window"]) {
                Ok(window) => window,
                Err(e) => return e,
            };
            if let Err(e) =
                enforce_window_action_policy(&window, cua_core::security::AppActionKind::Type)
            {
                return e;
            }
            let text = match required_str(args, "text") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let submit = args["submit"].as_bool().unwrap_or(false);
            let interval_ms = args["interval_ms"].as_u64().unwrap_or(8);
            // Validate the aim before touching the desktop: raising a window is a
            // side effect, and a call that is about to be refused should never have
            // changed what the user sees. It also means the containment answer
            // arrives on platforms where focusing is not implemented at all.
            let aim = match window_relative_point(&window, args["x"].as_i64(), args["y"].as_i64()) {
                Ok(aim) => aim,
                Err(e) => return e,
            };
            if let Err(e) = cua_engine_access::focus_window(window.id) {
                // A platform that has not implemented window activation is not a
                // transient failure: retrying `focus_failed` forever is how a caller
                // ends up believing the tool almost works. Say which one it is.
                let unsupported = matches!(e, cua_core::Error::Unsupported(_));
                return tool_err(json!({
                    "ok": false,
                    "error": {
                        "code": if unsupported { "unsupported" } else { "focus_failed" },
                        "message": e.to_string(),
                        "hint": unsupported.then_some("window_input needs window activation, which this platform has not implemented; use click with screen coordinates and type_text instead"),
                        "retry": !unsupported,
                    }
                }));
            }
            if let Some((px, py)) = aim {
                let action = Action::Click {
                    at: Point::new(px, py),
                    button: cua_core::MouseButton::Left,
                    double: false,
                };
                if let Err(e) = cua_io::apply(&action, 1.0) {
                    return tool_err(e);
                }
                record_agent_cursor((px, py));
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            let chars = text.chars().count();
            let type_action = Action::Type { text, interval_ms };
            if let Err(e) = cua_io::apply(&type_action, 1.0) {
                return tool_err(e);
            }
            if submit {
                let enter = Action::Key {
                    combo: "Return".into(),
                };
                if let Err(e) = cua_io::apply(&enter, 1.0) {
                    return tool_err(e);
                }
            }
            tool_ok(json!({
                "ok": true,
                "foreground": true,
                "window": window_brief(&window),
                "typed": true,
                "chars": chars,
                "submitted": submit,
            }))
        }
        "accessibility_tree" => {
            let max_nodes = args["max_nodes"].as_u64().unwrap_or(120) as usize;
            let depth = args["depth"].as_u64().unwrap_or(2) as usize;
            match cua_engine_access::snapshot(max_nodes, depth) {
                Ok(snap) => tool_ok(snap.to_text()),
                Err(e) => tool_err(e),
            }
        }
        "find_control" => {
            let target = match target_arg(args) {
                Ok(target) => target,
                Err(e) => return e,
            };
            let (max_nodes, max_depth) = action_limits(args);
            match cua_engine_access::find_target(&target, max_nodes, max_depth) {
                Ok(node) => tool_ok(json!({
                    "name": node.name,
                    "control_type": node.control_type,
                    "automation_id": node.automation_id,
                    "rect": { "x": node.rect.0, "y": node.rect.1, "w": node.rect.2, "h": node.rect.3 },
                    "center": { "x": node.rect.0 + node.rect.2 / 2, "y": node.rect.1 + node.rect.3 / 2 }
                })),
                Err(e) => tool_err(e),
            }
        }
        "set_control_text" => {
            let target = match target_arg(args) {
                Ok(target) => target,
                Err(e) => return e,
            };
            let text = match args["text"]
                .as_str()
                .or_else(|| args["value"].as_str())
                .map(str::to_string)
            {
                Some(t) => t,
                None => return tool_err("missing string argument `text`"),
            };
            let (max_nodes, max_depth) = action_limits(args);
            let win_id = args.get("window").filter(|v| !v.is_null()).and_then(|v| {
                window_arg_id(v).or_else(|| resolve_window_arg(v).ok().map(|w| w.id))
            });
            match cua_engine_access::set_value_target_in_window(
                win_id, &target, &text, max_nodes, max_depth,
            ) {
                Ok(Some(report)) => action_outcome_with_verification_crop(
                    format!(
                        "set text of {} \"{}\" ({} chars){}",
                        report.node.control_type,
                        report.node.name,
                        text.chars().count(),
                        effect_note(&report, true)
                    ),
                    &report,
                ),
                Ok(None) => tool_err(format!(
                    "control {} has no Value/EditableText pattern; focus it and use type_text",
                    cua_engine_access::target::describe_target(&target)
                )),
                Err(e) => tool_err(e),
            }
        }
        "control_state" => {
            let target = match target_arg(args) {
                Ok(target) => target,
                Err(e) => return e,
            };
            let (max_nodes, max_depth) = action_limits(args);
            match cua_engine_access::state_target(&target, max_nodes, max_depth) {
                Ok(state) => tool_ok(json!(state)),
                Err(e) => tool_err(e),
            }
        }
        "invoke_element" => {
            let index = args["index"]
                .as_u64()
                .or_else(|| args["element_index"].as_u64())
                .unwrap_or(u64::MAX) as usize;
            let background_preferred = args["background_preferred"].as_bool().unwrap_or(false);
            let resolved = match resolve_indexed_node(args, index, "invoke_element") {
                Ok(r) => r,
                Err(e) => return e,
            };
            if !background_preferred && !resolved.already_focused {
                if let Some(id) = resolved.focus_window {
                    if let Err(e) = cua_engine_access::focus_window(id) {
                        return tool_err(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
            }
            let verify_crop = args["verify_crop"].as_bool().unwrap_or(false);
            let cache_win = resolved.focus_window.or(resolved.node_window);
            let witness_before = capture_window_witness(cache_win);
            let selector = selector_for_node(&resolved.node);
            let mut invoke_res = cua_engine_access::invoke_resolved_node(cache_win, &resolved.node);
            if invoke_res.is_err() {
                if let Some(ref sel) = selector {
                    invoke_res = cua_engine_access::invoke_target_in_window(
                        cache_win,
                        &cua_engine_access::target::Target::by_name(sel),
                        cua_engine_access::DEFAULT_ACTION_NODES,
                        cua_engine_access::DEFAULT_ACTION_DEPTH,
                    );
                }
            }
            if !matches!(&invoke_res, Ok(Some(_))) {
                if let Some(cached) = lookup_desktop_element_cache(
                    cache_win,
                    &resolved.node.control_type,
                    &resolved.node.name,
                ) {
                    if selector.as_deref() != Some(cached.as_str()) {
                        invoke_res = cua_engine_access::invoke_target_in_window(
                            cache_win,
                            &cua_engine_access::target::Target::by_name(&cached),
                            cua_engine_access::DEFAULT_ACTION_NODES,
                            cua_engine_access::DEFAULT_ACTION_DEPTH,
                        );
                    }
                }
            }
            match invoke_res {
                Ok(Some(mut report)) => {
                    if report.effect == cua_engine_access::Effect::Unverifiable
                        && window_witness_changed(
                            &witness_before,
                            &capture_window_witness(cache_win),
                        )
                    {
                        report.effect = cua_engine_access::Effect::Changed;
                    }
                    if let Some(ref sel) = selector {
                        record_desktop_element_cache(
                            cache_win,
                            &report.node.control_type,
                            &report.node.name,
                            sel,
                        );
                    }
                    action_outcome_with_options(
                        format!(
                            "invoked {} \"{}\" via accessibility pattern{}",
                            report.node.control_type,
                            report.node.name,
                            effect_note(&report, false)
                        ),
                        &report,
                        cache_win,
                        verify_crop,
                    )
                }
                Ok(None) => {
                    if background_preferred && !resolved.already_focused {
                        if let Some(id) = resolved.focus_window {
                            if let Err(e) = cua_engine_access::focus_window(id) {
                                return tool_err(e);
                            }
                            std::thread::sleep(std::time::Duration::from_millis(60));
                        }
                    }
                    let Some(center) = control_center(resolved.node.rect) else {
                        return tool_err(format!(
                            "control at index {index} has no usable rectangle"
                        ));
                    };
                    let action = Action::Click {
                        at: Point::new(center.0, center.1),
                        button: cua_core::MouseButton::Left,
                        double: false,
                    };
                    match cua_io::apply(&action, 1.0) {
                        Ok(()) => {
                            record_agent_cursor(center);
                            tool_ok(format!(
                                "clicked {} \"{}\" at ({},{})",
                                resolved.node.control_type, resolved.node.name, center.0, center.1
                            ))
                        }
                        Err(e) => tool_err(e),
                    }
                }
                Err(e) => tool_err(e),
            }
        }
        "set_element_value" => {
            let index = args["index"]
                .as_u64()
                .or_else(|| args["element_index"].as_u64())
                .unwrap_or(u64::MAX) as usize;
            let text = match args["text"]
                .as_str()
                .or_else(|| args["value"].as_str())
                .map(str::to_string)
            {
                Some(v) => v,
                None => return tool_err("missing string argument `text`"),
            };
            let background_preferred = args["background_preferred"].as_bool().unwrap_or(false);
            let verify_crop = args["verify_crop"].as_bool().unwrap_or(false);
            let resolved = match resolve_indexed_node(args, index, "set_element_value") {
                Ok(r) => r,
                Err(e) => return e,
            };
            let node = resolved.node;
            if !background_preferred && !resolved.already_focused {
                if let Some(id) = resolved.focus_window {
                    if let Err(e) = cua_engine_access::focus_window(id) {
                        return tool_err(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
            }
            let cache_win = resolved.focus_window.or(resolved.node_window);
            let selector = selector_for_node(&node);
            let mut set_res = cua_engine_access::set_value_resolved_node(cache_win, &node, &text);
            if set_res.is_err() {
                if let Some(ref sel) = selector {
                    set_res = cua_engine_access::set_value_target_in_window(
                        cache_win,
                        &cua_engine_access::target::Target::by_name(sel),
                        &text,
                        cua_engine_access::DEFAULT_ACTION_NODES,
                        cua_engine_access::DEFAULT_ACTION_DEPTH,
                    );
                }
            }
            if !matches!(&set_res, Ok(Some(_))) {
                if let Some(cached) =
                    lookup_desktop_element_cache(cache_win, &node.control_type, &node.name)
                {
                    if selector.as_deref() != Some(cached.as_str()) {
                        set_res = cua_engine_access::set_value_target_in_window(
                            cache_win,
                            &cua_engine_access::target::Target::by_name(&cached),
                            &text,
                            cua_engine_access::DEFAULT_ACTION_NODES,
                            cua_engine_access::DEFAULT_ACTION_DEPTH,
                        );
                    }
                }
            }
            match set_res {
                Ok(Some(report)) => {
                    if let Some(ref sel) = selector {
                        record_desktop_element_cache(
                            cache_win,
                            &report.node.control_type,
                            &report.node.name,
                            sel,
                        );
                    }
                    action_outcome_with_options(
                        format!(
                            "set {} \"{}\" via Value/EditableText{}",
                            report.node.control_type,
                            report.node.name,
                            effect_note(&report, true)
                        ),
                        &report,
                        cache_win,
                        verify_crop,
                    )
                }
                Ok(None) => tool_err(format!(
                    "control at index {index} has no Value/EditableText pattern; use type_text"
                )),
                Err(e) => tool_err(e),
            }
        }
        "perform_secondary_action" => {
            let index = args["element_index"]
                .as_u64()
                .or_else(|| args["index"].as_u64())
                .unwrap_or(u64::MAX) as usize;
            let action = match required_str(args, "action") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let resolved = match resolve_indexed_node(args, index, "perform_secondary_action") {
                Ok(r) => r,
                Err(e) => return e,
            };
            let node = resolved.node;
            // The signature is what makes the target unambiguous, and only nodes
            // that came from a window observation carry one.
            if node.signature.is_empty() {
                return tool_err(json!({
                    "ok": false,
                    "error": {
                        "code": "missing_observation",
                        "message": format!(
                            "element_index {index} did not come from window_state; pass observation_id and element_index"
                        ),
                        "refetch": true,
                        "retry": true,
                    }
                }));
            }
            // A popup node is looked up inside the popup's own tree; activating
            // the owner window first would dismiss the popup.
            let Some(window_id) = resolved
                .node_window
                .or_else(|| window_arg_id(&args["window"]))
            else {
                return tool_err(
                    "perform_secondary_action needs the window the element belongs to; pass observation_id from window_state",
                );
            };

            // Check the advertised list before touching the control: guessing an
            // action name is how an agent "expands" the wrong widget.
            let requested = action.trim();
            if !node
                .actions
                .iter()
                .any(|a| a.eq_ignore_ascii_case(requested))
            {
                return tool_err(json!({
                    "ok": false,
                    "error": {
                        "code": "unsupported_action",
                        "message": format!(
                            "`{requested}` is not exposed by {} \"{}\"",
                            node.control_type, node.name
                        ),
                        "supported_actions": node.actions,
                        "refetch": false,
                        "retry": false,
                    }
                }));
            }

            // Most patterns only work on the window that owns the foreground; a
            // popup is already up, so leave the foreground alone for its nodes.
            if !resolved.already_focused {
                if let Some(id) = resolved.focus_window {
                    if let Err(e) = cua_engine_access::focus_window(id) {
                        return tool_err(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
            }

            match cua_engine_access::secondary_action(window_id, &node.signature, requested) {
                Ok(outcome) => tool_ok(json!({
                    "ok": true,
                    "action": outcome.action,
                    "element": {
                        "index": node.index,
                        "control_type": node.control_type,
                        "name": node.name,
                        "automation_id": node.automation_id,
                        "rect": { "x": node.rect.0, "y": node.rect.1, "w": node.rect.2, "h": node.rect.3 },
                    },
                    "state": outcome.state,
                    "supported_actions": outcome.supported,
                    "usage": "the state above is read back from the control; re-read window_state when the action was meant to change what is on screen",
                })),
                Err(e) => tool_err(e),
            }
        }
        "invoke_control" => {
            let target = match target_arg(args) {
                Ok(target) => target,
                Err(e) => return e,
            };
            let resolved_win = args
                .get("window")
                .filter(|v| !v.is_null())
                .and_then(|v| resolve_window_arg(v).ok());
            if let Some(ref w) = resolved_win {
                if let Err(e) =
                    enforce_window_action_policy(w, cua_core::security::AppActionKind::Click)
                {
                    return e;
                }
            }
            let win_id = resolved_win.as_ref().map(|w| w.id).or_else(|| {
                args.get("window")
                    .filter(|v| !v.is_null())
                    .and_then(window_arg_id)
            });
            // Prefer the accessibility action: no pointer movement and immune to
            // overlapping windows.
            let (max_nodes, max_depth) = action_limits(args);
            match cua_engine_access::invoke_target_in_window(win_id, &target, max_nodes, max_depth)
            {
                Ok(Some(report)) => {
                    return action_outcome_with_verification_crop(
                        format!(
                            "invoked {} \"{}\" via accessibility pattern{}",
                            report.node.control_type,
                            report.node.name,
                            effect_note(&report, false)
                        ),
                        &report,
                    )
                }
                Ok(None) => {}
                Err(e) => return tool_err(e),
            }
            match cua_engine_access::find_target_in_window(win_id, &target, max_nodes, max_depth) {
                Ok(node) => {
                    let Some(center) = control_center(node.rect) else {
                        return tool_err(format!(
                            "control {} reports no usable rectangle, so there is nothing to click",
                            cua_engine_access::target::describe_target(&target)
                        ));
                    };
                    let action = Action::Click {
                        at: Point::new(center.0, center.1),
                        button: cua_core::MouseButton::Left,
                        double: false,
                    };
                    match cua_io::apply(&action, 1.0) {
                        Ok(()) => {
                            record_agent_cursor(center);
                            tool_ok(format!(
                                "clicked {} \"{}\" at ({},{})",
                                node.control_type, node.name, center.0, center.1
                            ))
                        }
                        Err(e) => tool_err(e),
                    }
                }
                Err(e) => tool_err(e),
            }
        }
        "click" => {
            let observation_id = args["observation_id"].as_str();
            let element_index = args["element_index"].as_u64();
            let target_window: Option<u32>;
            let mut already_focused = false;
            let point: (i32, i32) = if let Some(index) = element_index {
                let resolved = match resolve_indexed_node(args, index as usize, "click") {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let (x, y) = match control_center(resolved.node.rect) {
                    Some(center) => center,
                    None => {
                        return stale_err(format!("element_index {index} has no usable rectangle"))
                    }
                };
                // A node inside a popup must not trigger activation of the
                // owner window: that closes the menu before the click lands.
                target_window = resolved.focus_window;
                already_focused = resolved.already_focused;
                (x, y)
            } else if let (Some(x), Some(y)) = (args["x"].as_f64(), args["y"].as_f64()) {
                let shot_id = args["screenshot_id"].as_str();
                match observation_id.and_then(observations::get) {
                    Some(obs) => {
                        let Some((shot, mapped)) = observations::point_in(&obs, shot_id, x, y)
                        else {
                            let known = observations::shot_ids(&obs);
                            return stale_err(format!(
                                "observation {} cannot map ({x},{y}) against screenshot {:?}; its images are [{}], and the point must lie inside the one you name",
                                obs.id,
                                shot_id.unwrap_or("the target window"),
                                known.join(", ")
                            ));
                        };
                        // A popup is already up and belongs to the foreground
                        // app; activating its owner can dismiss it, so only the
                        // target window's own image triggers a focus.
                        target_window = (shot.role == "target").then_some(obs.window_id);
                        mapped
                    }
                    None => {
                        if shot_id.is_some() {
                            return stale_err(
                                "screenshot_id needs the observation_id that returned it; re-run window_state",
                            );
                        }
                        let (x, y) = (x as i32, y as i32);
                        if let Err(e) = ensure_on_screen(x as i64, y as i64) {
                            return e;
                        }
                        target_window = window_arg_id(&args["window"]);
                        (x, y)
                    }
                }
            } else {
                return tool_err(
                    "click needs element_index + observation_id, or x/y (optionally with observation_id)",
                );
            };
            if !already_focused {
                if let Some(id) = target_window {
                    if !cua_engine_access::is_foreground_window(id) {
                        if let Err(e) = cua_engine_access::focus_window(id) {
                            return tool_err(json!({
                                "ok": false,
                                "error": {
                                    "code": "focus_failed",
                                    "message": e.to_string(),
                                    "retry": true,
                                }
                            }));
                        }
                        // Let the activation settle before the pointer moves: a click
                        // delivered to a window that has not come forward yet lands on
                        // whatever was in front.
                        std::thread::sleep(std::time::Duration::from_millis(60));
                    }
                }
            }
            let button = if args["middle"].as_bool().unwrap_or(false) {
                cua_core::MouseButton::Middle
            } else if args["right"].as_bool().unwrap_or(false) {
                cua_core::MouseButton::Right
            } else {
                cua_core::MouseButton::Left
            };
            let action = Action::Click {
                at: Point::new(point.0, point.1),
                button,
                double: args["double"].as_bool().unwrap_or(false),
            };
            match cua_io::apply(&action, 1.0) {
                Ok(()) => {
                    record_agent_cursor(point);
                    tool_ok(json!({
                        "ok": true,
                        "x": point.0,
                        "y": point.1,
                        "window": target_window,
                        "element_index": element_index,
                    }))
                }
                Err(e) => tool_err(e),
            }
        }
        "type_text" => {
            let text = match required_str(args, "text") {
                Ok(t) => t,
                Err(e) => return e,
            };
            let action = Action::Type {
                text: text.clone(),
                interval_ms: args["interval_ms"].as_u64().unwrap_or(6),
            };
            let before = read_focused_value();
            match cua_io::apply(&action, 1.0) {
                Ok(()) => {
                    // The control needs a moment to reflect the keystrokes it was
                    // sent; reading too early reports `unchanged` for a field that
                    // filled correctly one frame later.
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    let after = read_focused_value();
                    let effect = typed_effect(before.as_deref(), after.as_deref());
                    if cua_io::ascii_input_was_ime_corrupted(
                        &text,
                        before.as_deref(),
                        after.as_deref(),
                    ) {
                        return tool_err(json!({
                            "ok": false,
                            "error": {
                                "code": "ime_modified_text",
                                "message": format!(
                                    "sent {} ASCII characters but the focused field content was altered by an active IME (effect={}; observed field text: {:?})",
                                    text.chars().count(),
                                    effect.as_str(),
                                    after.as_deref().unwrap_or("<unreadable>")
                                ),
                                "expected_text": text,
                                "observed_field": after,
                                "hint": "Do NOT blindly re-run type (IME is still open). Use set_value with element_index on the target Edit control (UIA bypasses IME), or clipboard_set then key `ctrl+v` to paste.",
                                "retry": false
                            }
                        }));
                    }
                    tool_ok(type_note(text.chars().count(), effect, after.as_deref()))
                }
                Err(e) => tool_err(e),
            }
        }
        "scroll" => {
            let (Some(x), Some(y)) = (args["x"].as_i64(), args["y"].as_i64()) else {
                return tool_err("scroll requires integer x and y (physical pixels)");
            };
            let dy = args["dy"].as_i64().unwrap_or(0) as i32;
            let dx = args["dx"].as_i64().unwrap_or(0) as i32;
            if dy == 0 && dx == 0 {
                return tool_err("scroll requires a non-zero dy or dx");
            }
            if let Err(e) = ensure_on_screen(x, y) {
                return e;
            }
            let action = Action::Scroll {
                at: Point::new(x as i32, y as i32),
                dx,
                dy,
            };
            match cua_io::apply(&action, 1.0) {
                Ok(()) => {
                    record_agent_cursor((x as i32, y as i32));
                    tool_ok(format!("scrolled dx={dx} dy={dy} at ({x},{y})"))
                }
                Err(e) => tool_err(e),
            }
        }
        "move" => {
            let (Some(x), Some(y)) = (args["x"].as_i64(), args["y"].as_i64()) else {
                return tool_err("move requires integer x and y (physical pixels)");
            };
            if let Err(e) = ensure_on_screen(x, y) {
                return e;
            }
            let action = Action::Move {
                to: Point::new(x as i32, y as i32),
            };
            match cua_io::apply(&action, 1.0) {
                Ok(()) => {
                    record_agent_cursor((x as i32, y as i32));
                    tool_ok(format!("moved to ({x},{y})"))
                }
                Err(e) => tool_err(e),
            }
        }
        "drag" => {
            let coords = (
                args["x"].as_i64(),
                args["y"].as_i64(),
                args["x2"].as_i64(),
                args["y2"].as_i64(),
            );
            let (Some(x), Some(y), Some(x2), Some(y2)) = coords else {
                return tool_err("drag requires integer x, y, x2, y2 (physical pixels)");
            };
            if let Err(e) = ensure_on_screen(x, y).and_then(|_| ensure_on_screen(x2, y2)) {
                return e;
            }
            let action = Action::Drag {
                from: Point::new(x as i32, y as i32),
                to: Point::new(x2 as i32, y2 as i32),
            };
            match cua_io::apply(&action, 1.0) {
                Ok(()) => {
                    record_agent_cursor((x2 as i32, y2 as i32));
                    tool_ok(format!("dragged ({x},{y}) -> ({x2},{y2})"))
                }
                Err(e) => tool_err(e),
            }
        }
        "clipboard_get" => match cua_io::clipboard_get() {
            Ok(text) => tool_ok(text),
            Err(e) => tool_err(e),
        },
        "clipboard_set" => {
            let text = match required_str(args, "text") {
                Ok(t) => t,
                Err(e) => return e,
            };
            match cua_io::clipboard_set(&text) {
                Ok(()) => tool_ok(format!("copied {} chars", text.chars().count())),
                Err(e) => tool_err(e),
            }
        }
        "screen_info" => match cua_io::primary_display_metrics() {
            Ok(screen) => {
                let cursor = cua_io::cursor_position().ok();
                let prefs = cua_io::control::current_prefs();
                tool_ok(json!({
                    "width": screen.width,
                    "height": screen.height,
                    "origin": { "x": screen.origin.0, "y": screen.origin.1 },
                    "scale_factor": screen.scale_factor,
                    "dpi": cua_io::dpi_scale(),
                    "cursor": cursor.map(|(x, y)| json!({ "x": x, "y": y })),
                    "control": {
                        "owner": cua_io::supervise::current_owner().as_str(),
                        "manual_hold": cua_io::supervise::is_manual_hold(),
                        "policy": prefs.policy.as_str(),
                        "motion": prefs.motion.as_str(),
                        "visual_cursor": prefs.visual_cursor,
                    },
                }))
            }
            Err(e) => tool_err(e),
        },
        "pointer_control" => handle_pointer_control(args),
        "mouse_down" | "mouse_up" => {
            let button = match args["button"].as_str().unwrap_or("left") {
                "left" => cua_core::MouseButton::Left,
                "right" => cua_core::MouseButton::Right,
                "middle" => cua_core::MouseButton::Middle,
                other => return tool_err(format!("unknown button: {other}")),
            };
            match cua_io::mouse_button(button, name == "mouse_down") {
                Ok(()) => tool_ok(name),
                Err(e) => tool_err(e),
            }
        }
        "key_down" | "key_up" => {
            let combo = match required_str(args, "combo") {
                Ok(c) => c,
                Err(e) => return e,
            };
            match cua_io::key_state(&combo, name == "key_down") {
                Ok(()) => tool_ok(format!("{} {combo}", name)),
                Err(e) => tool_err(e),
            }
        }
        "key" => {
            let combo = match required_str(args, "combo") {
                Ok(c) => c,
                Err(e) => return e,
            };
            match cua_io::apply(
                &Action::Key {
                    combo: combo.clone(),
                },
                1.0,
            ) {
                Ok(()) => tool_ok(format!("sent key {combo}")),
                Err(e) => tool_err(e),
            }
        }
        other => tool_err(format!("unknown tool: {other}")),
    }
}

pub(super) fn handle_pointer_control(args: &Value) -> Value {
    let action = args["action"]
        .as_str()
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        action.as_str(),
        "status" | "acquire" | "release" | "toggle" | "configure" | "self_test"
    ) {
        return tool_err(format!(
            "unknown pointer_control action `{action}` (expected status, acquire, release, toggle, configure, or self_test)"
        ));
    }

    if action.as_str() == "self_test" {
        return tool_ok(cua_io::supervise::run_self_test());
    }

    let mut parsed_policy = None;
    if let Some(raw) = args["policy"].as_str() {
        let Some(p) = cua_io::control::parse_policy(raw) else {
            return tool_err(format!(
                "invalid control policy `{raw}` (expected manual, auto_yield, or unrestricted)"
            ));
        };
        parsed_policy = Some(p);
    }

    let mut parsed_motion = None;
    if let Some(raw) = args["motion"].as_str() {
        let Some(m) = cua_io::control::parse_motion(raw) else {
            return tool_err(format!(
                "invalid pointer motion `{raw}` (expected smooth or instant)"
            ));
        };
        parsed_motion = Some(m);
    }

    let mut parsed_visual_mode = None;
    let mut cycle_visual = false;
    if let Some(raw) = args["visual_mode"].as_str() {
        if raw.trim().eq_ignore_ascii_case("cycle") {
            cycle_visual = true;
        } else {
            let Some(vm) = cua_io::control::parse_visual_mode(raw) else {
                return tool_err(format!(
                    "invalid visual_mode `{raw}` (expected ambient, cursor_only, border_only, off, or cycle)"
                ));
            };
            parsed_visual_mode = Some(vm);
        }
    }

    let parsed_visual = args["visual_cursor"].as_bool();
    let parsed_auto_resume = args["auto_resume_ms"].as_u64();
    let parsed_auto_release = args["auto_release_after_action"].as_bool();

    let has_config_update = parsed_policy.is_some()
        || parsed_motion.is_some()
        || parsed_visual_mode.is_some()
        || cycle_visual
        || parsed_visual.is_some()
        || parsed_auto_resume.is_some()
        || parsed_auto_release.is_some();

    if has_config_update {
        let updated = cua_io::control::update_prefs(
            |prefs| {
                if let Some(p) = parsed_policy {
                    prefs.policy = p;
                }
                if let Some(m) = parsed_motion {
                    prefs.motion = m;
                    prefs.motion_manual = true;
                    if m == cua_io::control::PointerMotion::Smooth && parsed_visual.is_none() {
                        prefs.visual_cursor = true;
                    }
                }
                if cycle_visual {
                    prefs.visual_mode = prefs.visual_mode.next();
                    prefs.visual_cursor = prefs.visual_mode != cua_io::control::VisualMode::Off;
                } else if let Some(vm) = parsed_visual_mode {
                    prefs.visual_mode = vm;
                    if parsed_visual.is_none() {
                        prefs.visual_cursor = vm != cua_io::control::VisualMode::Off;
                    }
                }
                if let Some(v) = parsed_visual {
                    prefs.visual_cursor = v;
                }
                if let Some(ms) = parsed_auto_resume {
                    prefs.auto_resume_ms = ms.clamp(200, 60_000);
                }
                if let Some(ar) = parsed_auto_release {
                    prefs.auto_release_after_action = ar;
                }
            },
            true,
        );
        cua_io::supervise::sync_policy_settings();
        cua_io::supervise::sync_visual_mode_feedback(
            &updated,
            parsed_visual_mode.is_some() || cycle_visual,
        );
    }

    if let Some(show) = args["show_bar"].as_bool() {
        cua_io::supervise::set_bar_visible(show);
    }

    // An operator hotkey lock belongs to the human: AI cannot release it over MCP.
    // Physical hotkey, tray menu and bar `[交还AI]` call supervise internals directly and
    // are never subject to this MCP-only guard.
    if matches!(action.as_str(), "acquire" | "toggle") && cua_io::supervise::is_operator_hold() {
        let hooks_ok = cua_io::supervise::global_state().hooks_healthy();
        let report = cua_io::takeover::control_switch_hotkey_report(hooks_ok);
        let rec = report["recommended_control_switch"]
            .as_str()
            .unwrap_or("Ctrl+Alt+M");
        let channel = report["recommended_channel"]
            .as_str()
            .unwrap_or("register_hotkey");
        return tool_err(format!(
            "control_held_by_human: human manually locked mouse/keyboard via physical hotkey (operator_hold=true). AI is forbidden from releasing an operator lock via acquire/toggle — do NOT retry and do NOT loop. Ask the human to hand control back by pressing {rec} (channel: {channel}) or clicking [交还AI]/tray button."
        ));
    }

    match action.as_str() {
        "acquire" => {
            let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Agent);
        }
        "release" => {
            let _ = cua_io::supervise::set_owner(cua_io::control::ControlOwner::Human);
        }
        "toggle" => {
            let _ = cua_io::supervise::toggle_control_owner();
        }
        "status" | "configure" => {}
        _ => {}
    }

    let prefs = cua_io::control::current_prefs();
    let hooks_healthy = cua_io::supervise::global_state().hooks_healthy();
    let hotkey_health = cua_io::takeover::control_switch_hotkey_report(hooks_healthy);
    let lease_health = cua_io::supervise::lease_health_report();
    let hook_liveness = cua_io::takeover::hook_liveness_report();
    let mut warnings: Vec<String> = hotkey_health["warnings"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(hints) = lease_health["hints"].as_array() {
        for hint in hints.iter().filter_map(|v| v.as_str()) {
            warnings.push(hint.to_string());
        }
    }
    if let Some(reason) = hook_liveness["degraded_reason"].as_str() {
        warnings.push(format!("hook liveness: {reason}"));
    }
    let recommended_control_switch = hotkey_health["recommended_control_switch"]
        .as_str()
        .unwrap_or("Ctrl+Alt+M")
        .to_string();
    tool_ok(json!({
        "ok": true,
        "action": action,
        "owner": cua_io::supervise::current_owner().as_str(),
        "manual_hold": cua_io::supervise::is_manual_hold(),
        "operator_hold": cua_io::supervise::is_operator_hold(),
        "policy": prefs.policy.as_str(),
        "motion": prefs.motion.as_str(),
        "visual_cursor": prefs.visual_cursor,
        "visual_mode": prefs.visual_mode.as_str(),
        "auto_resume_ms": prefs.auto_resume_ms,
        "auto_release_after_action": prefs.auto_release_after_action,
        "supervision_active": cua_io::supervise::is_hub_active(),
        "automatic_yield_active": cua_io::supervise::supervision_enabled(),
        "hooks_healthy": hooks_healthy,
        "bar_visible": cua_io::supervise::is_bar_visible(),
        "recommended_control_switch": recommended_control_switch,
        "recommended_control_switch_channel": hotkey_health["recommended_channel"],
        "hotkey_health": hotkey_health,
        "lease_health": lease_health,
        "hook_liveness": hook_liveness,
        "warnings": warnings,
        "hotkeys": {
            "control_switch": "Ctrl+Alt+M",
            "control_switch_fallback": "Ctrl+Alt+P",
            "control_switch_fallbacks": ["Ctrl+Alt+P", "Ctrl+Alt+K", "Ctrl+Alt+F9"],
            "teach_toggle": "Ctrl+Alt+T",
            "visual_switch": "Ctrl+Alt+V",
            "pause_resume": "Ctrl+Alt+H",
            "supervision_bar": "Ctrl+Alt+O",
            "stop_task": "Ctrl+Alt+X"
        }
    }))
}

fn filter_snapshot(
    snap: &mut cua_engine_access::UiSnapshot,
    interactive_only: bool,
    container_filter: Option<&str>,
) {
    let needle = container_filter.map(|s| s.to_lowercase());
    let mut ancestor_match: Vec<(usize, bool)> = Vec::new();
    let mut kept = Vec::with_capacity(snap.nodes.len());

    for node in snap.nodes.drain(..) {
        while ancestor_match.last().is_some_and(|(d, _)| *d >= node.depth) {
            ancestor_match.pop();
        }
        let self_matches_container = needle.as_ref().is_none_or(|q| {
            node.name.to_lowercase().contains(q) || node.automation_id.to_lowercase().contains(q)
        });
        let in_container =
            needle.is_none() || self_matches_container || ancestor_match.iter().any(|(_, m)| *m);
        ancestor_match.push((node.depth, self_matches_container));

        if node.depth == 0 {
            kept.push(node);
            continue;
        }
        if !in_container {
            continue;
        }
        if interactive_only {
            let is_interactive = !node.actions.is_empty()
                || node.focused
                || node.selected
                || node.checked.is_some()
                || !node.value.is_empty()
                || matches!(
                    node.control_type.as_str(),
                    "Button"
                        | "Edit"
                        | "ComboBox"
                        | "CheckBox"
                        | "RadioButton"
                        | "MenuItem"
                        | "Menu"
                        | "TabItem"
                        | "ListItem"
                        | "TreeItem"
                        | "Hyperlink"
                        | "Spinner"
                        | "Slider"
                        | "Window"
                        | "Dialog"
                        | "Document"
                        | "ToolBar"
                );
            if !is_interactive {
                continue;
            }
        }
        kept.push(node);
    }

    snap.nodes = kept;
}

#[cfg(test)]
mod tests {
    use super::super::dialog_guard::DialogSummary;
    use super::{covered_by, is_actionable_dialog_summary};

    fn summary_with(body: &str, buttons: &[&str]) -> DialogSummary {
        DialogSummary {
            window_id: 1705348,
            pid: 10308,
            app: "powershell.exe".into(),
            title: "CuaVerifyNotice".into(),
            body: body.into(),
            buttons: buttons.iter().map(|s| (*s).to_string()).collect(),
            has_editable_fields: false,
            high_risk: false,
            focused: true,
        }
    }

    #[test]
    fn winforms_merged_popup_still_qualifies_for_active_dialog() {
        // H2 regression: WinForms merges the owned MessageBox node into the
        // owner's UIA tree so `covered_by` is true, yet `active_dialog` must
        // still be populated from that popup.
        let shown = [(782, 443, 782, 491), (834, 443, 276, 224)];
        let popup = (834, 443, 276, 224);
        assert!(covered_by(&shown, popup), "fixture must be covered");
        let summary = summary_with("Task finished safely", &["OK"]);
        assert!(is_actionable_dialog_summary(&summary, true));
        assert_eq!(summary.to_json()["buttons"][0], "OK");
    }

    #[test]
    fn dialog_summary_candidate_rules_preserve_high_risk_visibility() {
        let mut unfocused_buttons = summary_with("Done", &["OK"]);
        unfocused_buttons.focused = false;
        assert!(is_actionable_dialog_summary(&unfocused_buttons, false));

        let no_buttons = summary_with("Progress", &[]);
        assert!(is_actionable_dialog_summary(&no_buttons, true));
        assert!(!is_actionable_dialog_summary(&no_buttons, false));
        assert!(!is_actionable_dialog_summary(&summary_with("", &[]), true));

        let mut risky = summary_with("Confirm payment", &["Pay now"]);
        risky.high_risk = true;
        assert!(is_actionable_dialog_summary(&risky, true));
        assert_eq!(risky.to_json()["high_risk"], true);
    }
}
