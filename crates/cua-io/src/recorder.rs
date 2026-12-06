//! Low-overhead human demonstration recorder (`Ctrl+Alt+R` / `[● 录制]` / MCP `skill`).
//!
//! Design invariants:
//! 1. **Zero hook blocking**: Win32 `WH_MOUSE_LL` / `WH_KEYBOARD_LL` callbacks push
//!    lightweight [`RawInputEvent`] records over a bounded `try_send` channel in O(1)
//!    without locking mutexes, querying COM/UIA, or touching keyboard dead-key state.
//! 2. **Live off-hook target resolution**: A dedicated collector thread drains raw
//!    events within milliseconds while menus/dialogs are still open on screen,
//!    invoking an optional [`TargetResolver`] registered by `cua-cli` (`demo_recorder`)
//!    to capture window identity, UIA/AT-SPI semantic metadata, and current field values.
//! 3. **Security & noise filtering**: Clicks landing on the `CUA_Supervise_Bar` pill
//!    and `Ctrl+Alt+*` supervision hotkeys are discarded automatically. Events targeting
//!    `FORBIDDEN_APPS` (password vaults, credential dialogs) are dropped; password-masked
//!    controls (`is_password = true`) never store raw keystrokes.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cua_core::{Error, MouseButton, Result};
use serde::{Deserialize, Serialize};

use crate::takeover::now_ms;

const CHANNEL_CAPACITY: usize = 4_096;
const DOUBLE_CLICK_MAX_MS: u64 = 420;
const DOUBLE_CLICK_MAX_DIST_PX: i32 = 6;
const SCROLL_COALESCE_MS: u64 = 300;

/// Modifier bitmask captured alongside physical key/mouse events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub caps_lock: bool,
}

impl Modifiers {
    pub fn is_ctrl_alt_hotkey(self) -> bool {
        self.ctrl && self.alt
    }
}

/// Raw physical input sample pushed from low-level OS hooks (`O(1)`, lock-free `try_send`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RawInputEvent {
    MouseClick {
        x: i32,
        y: i32,
        button: MouseButton,
        ts_ms: u64,
    },
    MouseWheel {
        x: i32,
        y: i32,
        delta_y: i32,
        ts_ms: u64,
    },
    KeyDown {
        vk: u16,
        modifiers: Modifiers,
        ts_ms: u64,
    },
}

/// Semantic window & accessibility target resolved off-hook at the moment of interaction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedTargetHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub window_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_rect: Option<(i32, i32, u32, u32)>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub control_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// Current live text value exposed by UIA ValuePattern / EditableText (captures IME input).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    /// True when the control is password-masked (`UIA_IsPasswordPropertyId`).
    #[serde(default)]
    pub is_password: bool,
    /// True when the foreground window belongs to `FORBIDDEN_APPS` (credential managers, etc.).
    #[serde(default)]
    pub is_forbidden: bool,
}

/// Pluggable callback invoked on the collector thread (never on the Win32 hook thread).
///
/// Receives `Some((x, y))` for mouse events or `None` for keyboard focus lookup.
pub type TargetResolver =
    Arc<dyn Fn(Option<(i32, i32)>) -> Option<RecordedTargetHint> + Send + Sync>;

/// Enriched input event pairing a raw physical event with live target metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrichedInputEvent {
    pub raw: RawInputEvent,
    pub target: Option<RecordedTargetHint>,
}

/// High-level coalesced human demonstration step ready for `demo_recorder` compilation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordedStep {
    Click {
        x: i32,
        y: i32,
        button: MouseButton,
        double: bool,
        ts_ms: u64,
        target: Option<RecordedTargetHint>,
    },
    TypeText {
        /// Typed string (empty when `is_secret == true`).
        text: String,
        is_secret: bool,
        submit: bool,
        ts_ms: u64,
        target: Option<RecordedTargetHint>,
    },
    KeyCombo {
        combo: String,
        ts_ms: u64,
        target: Option<RecordedTargetHint>,
    },
    Scroll {
        x: i32,
        y: i32,
        clicks_y: i32,
        ts_ms: u64,
        target: Option<RecordedTargetHint>,
    },
}

/// Completed human demonstration recording session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedSession {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub raw_events: usize,
    pub dropped_forbidden: usize,
    pub steps: Vec<RecordedStep>,
}

/// Live status snapshot of the demonstration recorder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderStatus {
    pub recording: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub elapsed_ms: u64,
    pub raw_events: usize,
    pub coalesced_steps: usize,
    pub has_stopped_session: bool,
    pub last_stopped_steps: usize,
}

struct ActiveBuffer {
    session_id: String,
    name: Option<String>,
    started_at_ms: u64,
    events: Vec<EnrichedInputEvent>,
    dropped_forbidden: usize,
}

struct RecorderHub {
    tx: SyncSender<RawInputEvent>,
    active: Mutex<Option<ActiveBuffer>>,
    last_completed: Mutex<Option<RecordedSession>>,
    resolver: Mutex<Option<TargetResolver>>,
}

static RECORDING_FLAG: AtomicBool = AtomicBool::new(false);
static LIVE_STEP_ESTIMATE: AtomicUsize = AtomicUsize::new(0);
static NEXT_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
static RECORDER_HUB: OnceLock<Arc<RecorderHub>> = OnceLock::new();

fn hub() -> &'static Arc<RecorderHub> {
    RECORDER_HUB.get_or_init(|| {
        let (tx, rx) = sync_channel::<RawInputEvent>(CHANNEL_CAPACITY);
        let h = Arc::new(RecorderHub {
            tx,
            active: Mutex::new(None),
            last_completed: Mutex::new(None),
            resolver: Mutex::new(None),
        });
        let h_clone = h.clone();
        let _ = std::thread::Builder::new()
            .name("cua-demo-recorder".into())
            .spawn(move || collector_loop(rx, h_clone));
        h
    })
}

fn collector_loop(rx: Receiver<RawInputEvent>, hub: Arc<RecorderHub>) {
    while let Ok(raw) = rx.recv() {
        if !RECORDING_FLAG.load(Ordering::Acquire) {
            continue;
        }
        process_incoming_raw(&hub, raw);
    }
}

fn process_incoming_raw(hub: &RecorderHub, raw: RawInputEvent) {
    // 1. Ignore clicks on our own interactive supervision bar.
    match &raw {
        RawInputEvent::MouseClick { x, y, .. } | RawInputEvent::MouseWheel { x, y, .. } => {
            if crate::supervise::is_point_in_bar(*x, *y) {
                return;
            }
        }
        RawInputEvent::KeyDown { vk, modifiers, .. } => {
            // Ignore standalone modifier presses and Ctrl+Alt+* supervision hotkeys.
            if is_modifier_vk(*vk) || modifiers.is_ctrl_alt_hotkey() {
                return;
            }
        }
    }

    // 2. Resolve semantic target off-hook while UI state is still live.
    let point = match &raw {
        RawInputEvent::MouseClick { x, y, .. } | RawInputEvent::MouseWheel { x, y, .. } => {
            Some((*x, *y))
        }
        RawInputEvent::KeyDown { .. } => None,
    };
    let resolver = hub.resolver.lock().ok().and_then(|g| g.clone());
    let target = resolver.and_then(|f| f(point));

    if let Ok(mut guard) = hub.active.lock() {
        let Some(buf) = guard.as_mut() else {
            return;
        };
        if target.as_ref().is_some_and(|t| t.is_forbidden) {
            buf.dropped_forbidden += 1;
            return;
        }
        buf.events.push(EnrichedInputEvent { raw, target });
        let est = coalesce_events(&buf.events).len();
        LIVE_STEP_ESTIMATE.store(est, Ordering::Relaxed);
    }
}

/// Fast lock-free check used by `takeover.rs` hooks and `overlay.rs` paint loop.
#[inline]
pub fn is_recording() -> bool {
    RECORDING_FLAG.load(Ordering::Relaxed)
}

/// Approximate coalesced step count of the active recording for the supervision bar UI.
#[inline]
pub fn live_step_count() -> usize {
    LIVE_STEP_ESTIMATE.load(Ordering::Relaxed)
}

/// Non-blocking O(1) push called from Win32 low-level mouse/keyboard hook callbacks.
pub fn push_hook_event(event: RawInputEvent) {
    if !RECORDING_FLAG.load(Ordering::Relaxed) {
        return;
    }
    let _ = hub().tx.try_send(event);
}

/// Register the semantic window/accessibility target resolver (called by `cua-cli`).
pub fn register_target_resolver(resolver: TargetResolver) {
    if let Ok(mut g) = hub().resolver.lock() {
        *g = Some(resolver);
    }
}

/// Start a new human demonstration recording session.
pub fn start_recording(name: Option<&str>) -> Result<RecorderStatus> {
    let h = hub();
    let mut guard = h
        .active
        .lock()
        .map_err(|_| Error::Input("recorder state poisoned".into()))?;
    if guard.is_some() && RECORDING_FLAG.load(Ordering::Acquire) {
        return Err(Error::InvalidAction(
            "already_recording: a demonstration recording is already active; call record_stop first"
                .into(),
        ));
    }
    let seq = NEXT_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let started = now_ms();
    let session_id = format!("demo-{started}-{seq}");
    let clean_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    *guard = Some(ActiveBuffer {
        session_id: session_id.clone(),
        name: clean_name.clone(),
        started_at_ms: started,
        events: Vec::with_capacity(128),
        dropped_forbidden: 0,
    });
    LIVE_STEP_ESTIMATE.store(0, Ordering::Relaxed);
    RECORDING_FLAG.store(true, Ordering::Release);
    drop(guard);

    Ok(RecorderStatus {
        recording: true,
        session_id: Some(session_id),
        name: clean_name,
        elapsed_ms: 0,
        raw_events: 0,
        coalesced_steps: 0,
        has_stopped_session: h.last_completed.lock().ok().is_some_and(|g| g.is_some()),
        last_stopped_steps: 0,
    })
}

/// Stop the active demonstration recording and return the coalesced [`RecordedSession`].
/// Also stores the completed session so subsequent `take_last_session` calls (e.g. when
/// stopped via `Ctrl+Alt+R` or the `[■ 停止]` bar button before MCP `record_stop`) succeed.
pub fn stop_recording() -> Result<RecordedSession> {
    RECORDING_FLAG.store(false, Ordering::Release);
    // Allow any final in-flight hook event queued microseconds ago to drain.
    std::thread::sleep(Duration::from_millis(20));

    let h = hub();
    // Capture final focused value snapshot if the user finished typing in an IME/Edit box
    // without pressing Enter or clicking elsewhere before stopping.
    let final_focus_hint = h
        .resolver
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .and_then(|f| f(None));

    let mut guard = h
        .active
        .lock()
        .map_err(|_| Error::Input("recorder state poisoned".into()))?;
    let Some(mut buf) = guard.take() else {
        return Err(Error::InvalidAction(
            "not_recording: no active demonstration recording".into(),
        ));
    };

    if let Some(hint) = final_focus_hint {
        if !hint.is_forbidden {
            // Update the trailing key event's target value if it belongs to the same control.
            if let Some(last) = buf.events.last_mut() {
                if matches!(last.raw, RawInputEvent::KeyDown { .. }) && hint.current_value.is_some()
                {
                    last.target = Some(hint);
                }
            }
        }
    }

    let steps = coalesce_events(&buf.events);
    LIVE_STEP_ESTIMATE.store(0, Ordering::Relaxed);
    let session = RecordedSession {
        session_id: buf.session_id,
        name: buf.name,
        started_at_ms: buf.started_at_ms,
        ended_at_ms: now_ms(),
        raw_events: buf.events.len(),
        dropped_forbidden: buf.dropped_forbidden,
        steps,
    };
    drop(guard);

    if let Ok(mut last) = h.last_completed.lock() {
        *last = Some(session.clone());
    }
    Ok(session)
}

/// Toggle recording on/off (invoked by `Ctrl+Alt+R` hotkey and `[● 录制]`/`[■ 停止]` button).
pub fn toggle_recording() -> Result<RecorderStatus> {
    if is_recording() {
        let _ = stop_recording()?;
        Ok(recorder_status())
    } else {
        start_recording(None)
    }
}

/// Consume the most recently stopped [`RecordedSession`] (if any).
pub fn take_last_session() -> Option<RecordedSession> {
    hub().last_completed.lock().ok().and_then(|mut g| g.take())
}

/// Peek at the most recently stopped [`RecordedSession`] without consuming it.
pub fn peek_last_session() -> Option<RecordedSession> {
    hub().last_completed.lock().ok().and_then(|g| g.clone())
}

/// Query current recorder status without mutating state.
pub fn recorder_status() -> RecorderStatus {
    let h = hub();
    let (has_stopped, last_steps) = h
        .last_completed
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| (true, s.steps.len())))
        .unwrap_or((false, 0));

    if let Ok(guard) = h.active.lock() {
        if let Some(buf) = guard.as_ref() {
            let steps = coalesce_events(&buf.events).len();
            return RecorderStatus {
                recording: RECORDING_FLAG.load(Ordering::Relaxed),
                session_id: Some(buf.session_id.clone()),
                name: buf.name.clone(),
                elapsed_ms: now_ms().saturating_sub(buf.started_at_ms),
                raw_events: buf.events.len(),
                coalesced_steps: steps,
                has_stopped_session: has_stopped,
                last_stopped_steps: last_steps,
            };
        }
    }

    RecorderStatus {
        recording: false,
        session_id: None,
        name: None,
        elapsed_ms: 0,
        raw_events: 0,
        coalesced_steps: 0,
        has_stopped_session: has_stopped,
        last_stopped_steps: last_steps,
    }
}

/// Synchronously inject an enriched event into the active session (deterministic test helper).
pub fn feed_enriched_event(event: EnrichedInputEvent) -> Result<()> {
    let h = hub();
    let mut guard = h
        .active
        .lock()
        .map_err(|_| Error::Input("recorder state poisoned".into()))?;
    let Some(buf) = guard.as_mut() else {
        return Err(Error::InvalidAction("not_recording".into()));
    };
    if event.target.as_ref().is_some_and(|t| t.is_forbidden) {
        buf.dropped_forbidden += 1;
        return Ok(());
    }
    buf.events.push(event);
    LIVE_STEP_ESTIMATE.store(coalesce_events(&buf.events).len(), Ordering::Relaxed);
    Ok(())
}

/// Reset global recorder state for isolated unit tests.
pub fn reset_for_tests() {
    RECORDING_FLAG.store(false, Ordering::SeqCst);
    LIVE_STEP_ESTIMATE.store(0, Ordering::SeqCst);
    let h = hub();
    if let Ok(mut a) = h.active.lock() {
        *a = None;
    }
    if let Ok(mut l) = h.last_completed.lock() {
        *l = None;
    }
}

/// Coalesce low-level enriched physical events into clean semantic [`RecordedStep`]s.
///
/// Rules:
/// - Consecutive printable keystrokes + `Backspace` edits coalesce into one `TypeText`.
/// - Password targets (`is_password == true`) mark `is_secret = true` and clear `text`.
/// - `Enter` right after typing sets `submit = true` on `TypeText` instead of emitting a separate key step.
/// - Two left clicks within `DOUBLE_CLICK_MAX_MS` and `DOUBLE_CLICK_MAX_DIST_PX` merge into `double = true`.
/// - Consecutive wheel ticks within `SCROLL_COALESCE_MS` merge into a single `Scroll`.
pub fn coalesce_events(events: &[EnrichedInputEvent]) -> Vec<RecordedStep> {
    let mut out: Vec<RecordedStep> = Vec::new();
    let mut typing_buf = String::new();
    let mut typing_secret = false;
    let mut typing_ts: u64 = 0;
    let mut typing_target: Option<RecordedTargetHint> = None;
    let mut typing_last_live_val: Option<String> = None;

    let flush_typing = |out: &mut Vec<RecordedStep>,
                        buf: &mut String,
                        secret: &mut bool,
                        ts: &mut u64,
                        target: &mut Option<RecordedTargetHint>,
                        live_val: &mut Option<String>,
                        submit: bool| {
        if !*secret && buf.is_empty() && live_val.is_none() {
            return false;
        }
        let final_text = if *secret {
            String::new()
        } else if let Some(val) = live_val.take().filter(|v| !v.is_empty()) {
            // If UIA ValuePattern observed IME/Unicode text and raw ASCII buffer was empty
            // (e.g. Pinyin IME VK_PACKET) or shorter, prefer the authoritative control value
            // when raw buffer had no ASCII or control had non-ASCII text.
            if buf.is_empty() || !val.is_ascii() {
                val
            } else {
                std::mem::take(buf)
            }
        } else {
            std::mem::take(buf)
        };
        buf.clear();
        if !*secret && final_text.is_empty() {
            *target = None;
            return false;
        }
        out.push(RecordedStep::TypeText {
            text: final_text,
            is_secret: *secret,
            submit,
            ts_ms: *ts,
            target: target.take(),
        });
        *secret = false;
        *ts = 0;
        true
    };

    for ev in events {
        if ev.target.as_ref().is_some_and(|t| t.is_forbidden) {
            continue;
        }
        match &ev.raw {
            RawInputEvent::MouseClick {
                x,
                y,
                button,
                ts_ms,
            } => {
                let _ = flush_typing(
                    &mut out,
                    &mut typing_buf,
                    &mut typing_secret,
                    &mut typing_ts,
                    &mut typing_target,
                    &mut typing_last_live_val,
                    false,
                );
                // Merge double-click on Left button.
                if *button == MouseButton::Left {
                    if let Some(RecordedStep::Click {
                        x: px,
                        y: py,
                        button: MouseButton::Left,
                        double,
                        ts_ms: pts,
                        ..
                    }) = out.last_mut()
                    {
                        if !*double
                            && ts_ms.saturating_sub(*pts) <= DOUBLE_CLICK_MAX_MS
                            && (*x - *px).abs() <= DOUBLE_CLICK_MAX_DIST_PX
                            && (*y - *py).abs() <= DOUBLE_CLICK_MAX_DIST_PX
                        {
                            *double = true;
                            continue;
                        }
                    }
                }
                out.push(RecordedStep::Click {
                    x: *x,
                    y: *y,
                    button: *button,
                    double: false,
                    ts_ms: *ts_ms,
                    target: ev.target.clone(),
                });
            }
            RawInputEvent::MouseWheel {
                x,
                y,
                delta_y,
                ts_ms,
            } => {
                let _ = flush_typing(
                    &mut out,
                    &mut typing_buf,
                    &mut typing_secret,
                    &mut typing_ts,
                    &mut typing_target,
                    &mut typing_last_live_val,
                    false,
                );
                let clicks = if *delta_y == 0 {
                    0
                } else {
                    (*delta_y / 120).clamp(-20, 20)
                };
                let clicks = if clicks == 0 {
                    delta_y.signum()
                } else {
                    clicks
                };
                if let Some(RecordedStep::Scroll {
                    clicks_y,
                    ts_ms: pts,
                    ..
                }) = out.last_mut()
                {
                    if ts_ms.saturating_sub(*pts) <= SCROLL_COALESCE_MS {
                        *clicks_y += clicks;
                        *pts = *ts_ms;
                        continue;
                    }
                }
                out.push(RecordedStep::Scroll {
                    x: *x,
                    y: *y,
                    clicks_y: clicks,
                    ts_ms: *ts_ms,
                    target: ev.target.clone(),
                });
            }
            RawInputEvent::KeyDown {
                vk,
                modifiers,
                ts_ms,
            } => {
                if is_modifier_vk(*vk) || modifiers.is_ctrl_alt_hotkey() {
                    continue;
                }
                let is_pw = ev.target.as_ref().is_some_and(|t| t.is_password);

                // Backspace edits active typing buffer when no Ctrl/Alt/Win modifier is held.
                if *vk == 0x08
                    && !modifiers.ctrl
                    && !modifiers.alt
                    && !modifiers.win
                    && (typing_secret || !typing_buf.is_empty())
                {
                    typing_buf.pop();
                    if let Some(val) = ev.target.as_ref().and_then(|t| t.current_value.clone()) {
                        typing_last_live_val = Some(val);
                    }
                    continue;
                }

                // Enter right after typing flushes with `submit = true`.
                if *vk == 0x0D && !modifiers.ctrl && !modifiers.alt && !modifiers.win {
                    if let Some(val) = ev.target.as_ref().and_then(|t| t.current_value.clone()) {
                        typing_last_live_val = Some(val);
                    }
                    if flush_typing(
                        &mut out,
                        &mut typing_buf,
                        &mut typing_secret,
                        &mut typing_ts,
                        &mut typing_target,
                        &mut typing_last_live_val,
                        true,
                    ) {
                        continue;
                    }
                }

                // Printable character without Ctrl/Alt/Win -> append to typing buffer.
                if !modifiers.ctrl && !modifiers.alt && !modifiers.win {
                    if let Some(ch) = vk_to_printable(*vk, modifiers.shift, modifiers.caps_lock) {
                        if typing_ts == 0 {
                            typing_ts = *ts_ms;
                        }
                        if typing_target.is_none() {
                            // Inherit preceding Click target if key event has no richer target.
                            typing_target = ev.target.clone().or_else(|| {
                                out.last().and_then(|prev| match prev {
                                    RecordedStep::Click { target, .. } => target.clone(),
                                    _ => None,
                                })
                            });
                        }
                        if is_pw || typing_target.as_ref().is_some_and(|t| t.is_password) {
                            typing_secret = true;
                            typing_buf.clear();
                        } else {
                            typing_buf.push(ch);
                        }
                        if let Some(val) = ev.target.as_ref().and_then(|t| t.current_value.clone())
                        {
                            typing_last_live_val = Some(val);
                        }
                        continue;
                    }
                    // VK_PACKET (0xE7) / IME composition key: record live value if present.
                    if *vk == 0xE7 || *vk == 0xE5 {
                        if typing_ts == 0 {
                            typing_ts = *ts_ms;
                        }
                        if typing_target.is_none() {
                            typing_target = ev.target.clone();
                        }
                        if let Some(val) = ev.target.as_ref().and_then(|t| t.current_value.clone())
                        {
                            typing_last_live_val = Some(val);
                        }
                        continue;
                    }
                }

                // Any non-printable key or shortcut flushes active typing first.
                let _ = flush_typing(
                    &mut out,
                    &mut typing_buf,
                    &mut typing_secret,
                    &mut typing_ts,
                    &mut typing_target,
                    &mut typing_last_live_val,
                    false,
                );
                if let Some(combo) = vk_to_combo(*vk, *modifiers) {
                    out.push(RecordedStep::KeyCombo {
                        combo,
                        ts_ms: *ts_ms,
                        target: ev.target.clone(),
                    });
                }
            }
        }
    }

    let _ = flush_typing(
        &mut out,
        &mut typing_buf,
        &mut typing_secret,
        &mut typing_ts,
        &mut typing_target,
        &mut typing_last_live_val,
        false,
    );
    out
}

pub fn is_modifier_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x14 | 0x5B | 0x5C | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5
    )
}

/// Pure, side-effect-free Win32 virtual-key to printable ASCII mapper.
/// Never calls `ToUnicode`, so foreground app dead-key state is never corrupted.
pub fn vk_to_printable(vk: u16, shift: bool, caps_lock: bool) -> Option<char> {
    match vk {
        0x20 => Some(' '),
        0x30..=0x39 => {
            let idx = (vk - 0x30) as usize;
            const DIGITS: [char; 10] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
            const SHIFTED: [char; 10] = [')', '!', '@', '#', '$', '%', '^', '&', '*', '('];
            Some(if shift { SHIFTED[idx] } else { DIGITS[idx] })
        }
        0x41..=0x5A => {
            let base = (b'a' + (vk - 0x41) as u8) as char;
            let upper = shift ^ caps_lock;
            Some(if upper {
                base.to_ascii_uppercase()
            } else {
                base
            })
        }
        // Numpad 0..9
        0x60..=0x69 => Some((b'0' + (vk - 0x60) as u8) as char),
        0x6A => Some('*'),
        0x6B => Some('+'),
        0x6D => Some('-'),
        0x6E => Some('.'),
        0x6F => Some('/'),
        // OEM US standard punctuation
        0xBA => Some(if shift { ':' } else { ';' }),
        0xBB => Some(if shift { '+' } else { '=' }),
        0xBC => Some(if shift { '<' } else { ',' }),
        0xBD => Some(if shift { '_' } else { '-' }),
        0xBE => Some(if shift { '>' } else { '.' }),
        0xBF => Some(if shift { '?' } else { '/' }),
        0xC0 => Some(if shift { '~' } else { '`' }),
        0xDB => Some(if shift { '{' } else { '[' }),
        0xDC => Some(if shift { '|' } else { '\\' }),
        0xDD => Some(if shift { '}' } else { ']' }),
        0xDE => Some(if shift { '"' } else { '\'' }),
        _ => None,
    }
}

/// Map non-printable keys or modifier shortcuts to `cua-hub` key combo syntax.
pub fn vk_to_combo(vk: u16, modifiers: Modifiers) -> Option<String> {
    let key_name = match vk {
        0x08 => "BackSpace",
        0x09 => "Tab",
        0x0D => "Return",
        0x1B => "Escape",
        0x20 => "space",
        0x21 => "Page_Up",
        0x22 => "Page_Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2E => "Delete",
        0x30..=0x39 => {
            let ch = (b'0' + (vk - 0x30) as u8) as char;
            return Some(prefix_mods(modifiers, &ch.to_string()));
        }
        0x41..=0x5A => {
            let ch = (b'a' + (vk - 0x41) as u8) as char;
            return Some(prefix_mods(modifiers, &ch.to_string()));
        }
        0x70..=0x7B => {
            let f_num = vk - 0x70 + 1;
            return Some(prefix_mods(modifiers, &format!("F{f_num}")));
        }
        _ => return None,
    };
    Some(prefix_mods(modifiers, key_name))
}

fn prefix_mods(m: Modifiers, base: &str) -> String {
    let mut parts = Vec::new();
    if m.ctrl {
        parts.push("ctrl");
    }
    if m.alt {
        parts.push("alt");
    }
    if m.shift {
        parts.push("shift");
    }
    if m.win {
        parts.push("super");
    }
    parts.push(base);
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_RECORDER_LOCK: Mutex<()> = Mutex::new(());

    fn key(vk: u16, shift: bool, ctrl: bool, ts_ms: u64) -> EnrichedInputEvent {
        EnrichedInputEvent {
            raw: RawInputEvent::KeyDown {
                vk,
                modifiers: Modifiers {
                    ctrl,
                    alt: false,
                    shift,
                    win: false,
                    caps_lock: false,
                },
                ts_ms,
            },
            target: None,
        }
    }

    #[test]
    fn coalesces_typing_with_backspace_submit_double_click_and_shortcuts() {
        let edit_hint = RecordedTargetHint {
            window_id: Some(101),
            app: "notepad".into(),
            window_title: "Untitled - Notepad".into(),
            control_type: "Edit".into(),
            name: "Search".into(),
            automation_id: "SearchBox".into(),
            ..Default::default()
        };

        let events = vec![
            // Double left click at (200, 150) within 180ms
            EnrichedInputEvent {
                raw: RawInputEvent::MouseClick {
                    x: 200,
                    y: 150,
                    button: MouseButton::Left,
                    ts_ms: 100,
                },
                target: Some(edit_hint.clone()),
            },
            EnrichedInputEvent {
                raw: RawInputEvent::MouseClick {
                    x: 202,
                    y: 151,
                    button: MouseButton::Left,
                    ts_ms: 280,
                },
                target: Some(edit_hint.clone()),
            },
            // Type "Hi!" with a typo + Backspace: 'H', 'x', Backspace, 'i', '!' + Enter
            key(0x48, true, false, 400),  // 'H'
            key(0x58, false, false, 430), // 'x'
            key(0x08, false, false, 460), // Backspace
            key(0x49, false, false, 490), // 'i'
            key(0x31, true, false, 520),  // '!'
            key(0x0D, false, false, 560), // Enter -> submit=true
            // Ctrl+S shortcut
            key(0x53, false, true, 700),
        ];

        let steps = coalesce_events(&events);
        assert_eq!(steps.len(), 3, "got {steps:?}");
        assert!(matches!(
            &steps[0],
            RecordedStep::Click {
                x: 200,
                y: 150,
                double: true,
                ..
            }
        ));
        match &steps[1] {
            RecordedStep::TypeText {
                text,
                is_secret,
                submit,
                target,
                ..
            } => {
                assert_eq!(text, "Hi!");
                assert!(!is_secret);
                assert!(*submit);
                assert_eq!(
                    target.as_ref().map(|t| t.automation_id.as_str()),
                    Some("SearchBox")
                );
            }
            other => panic!("expected TypeText, got {other:?}"),
        }
        assert!(matches!(
            &steps[2],
            RecordedStep::KeyCombo { combo, .. } if combo == "ctrl+s"
        ));
    }

    #[test]
    fn redacts_password_fields_and_drops_forbidden_apps() {
        let pw_hint = RecordedTargetHint {
            app: "chrome".into(),
            control_type: "Edit".into(),
            name: "Password".into(),
            is_password: true,
            ..Default::default()
        };
        let forbidden_hint = RecordedTargetHint {
            app: "KeePassXC".into(),
            window_title: "Vault - KeePassXC".into(),
            is_forbidden: true,
            ..Default::default()
        };

        let events = vec![
            EnrichedInputEvent {
                raw: RawInputEvent::MouseClick {
                    x: 50,
                    y: 50,
                    button: MouseButton::Left,
                    ts_ms: 10,
                },
                target: Some(forbidden_hint),
            },
            EnrichedInputEvent {
                raw: RawInputEvent::KeyDown {
                    vk: 0x41, // 'a'
                    modifiers: Modifiers::default(),
                    ts_ms: 20,
                },
                target: Some(pw_hint.clone()),
            },
            EnrichedInputEvent {
                raw: RawInputEvent::KeyDown {
                    vk: 0x42, // 'b'
                    modifiers: Modifiers::default(),
                    ts_ms: 30,
                },
                target: Some(pw_hint),
            },
        ];

        let steps = coalesce_events(&events);
        assert_eq!(steps.len(), 1);
        match &steps[0] {
            RecordedStep::TypeText {
                text, is_secret, ..
            } => {
                assert!(*is_secret, "password control must flag is_secret");
                assert!(text.is_empty(), "plaintext password must never be retained");
            }
            other => panic!("unexpected step: {other:?}"),
        }
    }

    #[test]
    fn start_feed_stop_and_take_last_session_lifecycle() {
        let _guard = TEST_RECORDER_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_for_tests();

        let st = start_recording(Some("export_demo")).unwrap();
        assert!(st.recording);
        assert_eq!(st.name.as_deref(), Some("export_demo"));
        assert!(start_recording(None).is_err(), "double start must fail");

        feed_enriched_event(key(0x41, false, false, 100)).unwrap();
        let mid = recorder_status();
        assert!(mid.recording);
        assert_eq!(mid.raw_events, 1);
        assert_eq!(mid.coalesced_steps, 1);

        let session = stop_recording().unwrap();
        assert_eq!(session.name.as_deref(), Some("export_demo"));
        assert_eq!(session.steps.len(), 1);

        let after = recorder_status();
        assert!(!after.recording);
        assert!(after.has_stopped_session);
        assert_eq!(after.last_stopped_steps, 1);

        let taken = take_last_session().expect("stopped session stored");
        assert_eq!(taken.session_id, session.session_id);
        assert!(take_last_session().is_none());
        reset_for_tests();
    }
}
