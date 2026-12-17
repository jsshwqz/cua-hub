//! Supervision mode for cua-hub: one interactive control bar + human takeover.
//!
//! 监督模式把"运行态显示"与"人工接管"合成一个概念：
//!
//! - **开**：屏幕上有一条交互式控制条（可点按钮、可拖动、位置持久化、对截屏
//!   隐形），低级钩子同时上岗——真人物理输入立即暂停 agent。
//! - **关**：纯后台——无窗口、钩子不拦输入，agent 不受任何干扰。
//!
//! 控制条**不绑定单次任务生命周期**：它是进程级单例（serve 模式下跨任务常驻，
//! 任务结束后进入"待机"态），带 ⏻（监督开/关）与 ✕（优雅结束）两个按钮，
//! `Ctrl+Alt+O` 全局热键随时显隐/开关兜底。
//!
//! Agent 正在执行动作的瞬间，控制条临时恢复点击穿透（`WS_EX_TRANSPARENT`），
//! 保证模型选中的坐标落在真实目标上而不是被控制条挡住；动作结束立即恢复可交互。
//!
//! 非 Windows 平台编译为 no-op。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cua_core::{Error, Result};

use crate::control::{self, ControlOwner, ControlPolicy, ControlPreferences, RippleKind};
use crate::takeover::TakeoverState;

/// Everything the runner, the bar window, the cursor halo, and the hook thread share.
pub struct Supervision {
    /// Takeover state machine (`RUNNING`/`PAUSED`/`STOPPED`).
    pub state: Arc<TakeoverState>,
    /// 监督开/关：关 = 纯后台（钩子不拦、条隐藏、agent 不被打断）。
    pub enabled: Arc<AtomicBool>,
    /// 控制条显/隐（⏻ 关闭、`Ctrl+Alt+O`、任务结束后的待机都走这里）。
    pub visible: Arc<AtomicBool>,
    /// ✕ 按钮按下：runner 优雅收尾（写审计）后进程自然退出。
    pub quit: Arc<AtomicBool>,
    /// agent 正在执行输入动作：控制条临时点击穿透，动作结束恢复交互。
    pub action: Arc<AtomicBool>,
    #[cfg(windows)]
    bar: Option<crate::overlay::WindowsBar>,
}

#[cfg(windows)]
struct PassiveVisualHud {
    ambient: Option<crate::ambient_hud::WindowsAmbientHud>,
    cursor: Option<crate::cursor_overlay::WindowsCursorOverlay>,
}

static HUB: Mutex<Option<Arc<Supervision>>> = Mutex::new(None);
#[cfg(windows)]
static PASSIVE_HUD: OnceLock<PassiveVisualHud> = OnceLock::new();
static LAST_VIRTUAL_X: AtomicI32 = AtomicI32::new(420);
static LAST_VIRTUAL_Y: AtomicI32 = AtomicI32::new(280);
static HAS_LAST_VIRTUAL: AtomicBool = AtomicBool::new(false);
static GLOBAL_STATE: OnceLock<Arc<TakeoverState>> = OnceLock::new();
static EXPLICITLY_DISABLED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static RECORDING_HOOKS_MOUNTED: AtomicBool = AtomicBool::new(false);
static BAR_HAS_BOUNDS: AtomicBool = AtomicBool::new(false);
static BAR_LEFT: AtomicI32 = AtomicI32::new(0);
static BAR_TOP: AtomicI32 = AtomicI32::new(0);
static BAR_RIGHT: AtomicI32 = AtomicI32::new(0);
static BAR_BOTTOM: AtomicI32 = AtomicI32::new(0);

/// Update the screen-space rectangle of the supervision bar for hit-exclusion during recording.
pub fn update_bar_bounds(left: i32, top: i32, right: i32, bottom: i32) {
    BAR_LEFT.store(left, Ordering::Relaxed);
    BAR_TOP.store(top, Ordering::Relaxed);
    BAR_RIGHT.store(right, Ordering::Relaxed);
    BAR_BOTTOM.store(bottom, Ordering::Relaxed);
    BAR_HAS_BOUNDS.store(true, Ordering::Release);
}

/// Returns `true` when `(x, y)` lands inside the visible supervision control bar.
pub fn is_point_in_bar(x: i32, y: i32) -> bool {
    if !BAR_HAS_BOUNDS.load(Ordering::Acquire) || !is_bar_visible() {
        return false;
    }
    let l = BAR_LEFT.load(Ordering::Relaxed);
    let t = BAR_TOP.load(Ordering::Relaxed);
    let r = BAR_RIGHT.load(Ordering::Relaxed);
    let b = BAR_BOTTOM.load(Ordering::Relaxed);
    x >= l && x < r && y >= t && y < b
}

fn current_hub() -> Option<Arc<Supervision>> {
    HUB.lock().ok().and_then(|hub| hub.clone())
}

/// Single process-wide takeover state machine shared across Windows hooks,
/// control bar, MCP `pointer_control`, and `input::apply` gate checks.
pub fn global_state() -> &'static Arc<TakeoverState> {
    GLOBAL_STATE.get_or_init(|| {
        let st = Arc::new(TakeoverState::new());
        st.set_idle_auto_resume_ms(control::current_prefs().auto_resume_ms);
        st
    })
}

pub fn set_explicitly_disabled(disabled: bool) {
    EXPLICITLY_DISABLED.store(disabled, Ordering::Relaxed);
    if disabled {
        if let Some(sup) = current_hub() {
            sup.disable();
        }
    }
}

#[cfg(windows)]
fn passive_hud() -> Option<&'static PassiveVisualHud> {
    if std::env::var_os("CI").is_some() {
        return None;
    }
    Some(PASSIVE_HUD.get_or_init(|| PassiveVisualHud {
        ambient: crate::ambient_hud::WindowsAmbientHud::start(),
        cursor: crate::cursor_overlay::WindowsCursorOverlay::start(),
    }))
}

/// Mount the zero-obstruction Windows System Tray visual-mode switch (`Ctrl+Alt+V`),
/// 4-edge click-through aurora border, and 2nd virtual pointer overlay on startup
/// (even when `--no-supervise` disables the bulky top bar & takeover hooks).
pub fn init_passive_visual_hud() {
    #[cfg(windows)]
    {
        let _ = passive_hud();
    }
}

fn remember_virtual_xy(x: i32, y: i32) {
    LAST_VIRTUAL_X.store(x, Ordering::Relaxed);
    LAST_VIRTUAL_Y.store(y, Ordering::Relaxed);
    HAS_LAST_VIRTUAL.store(true, Ordering::Release);
}

#[cfg(windows)]
fn fallback_virtual_xy() -> Option<(i32, i32)> {
    if HAS_LAST_VIRTUAL.load(Ordering::Acquire) {
        Some((
            LAST_VIRTUAL_X.load(Ordering::Relaxed),
            LAST_VIRTUAL_Y.load(Ordering::Relaxed),
        ))
    } else {
        crate::input::cursor_position().ok()
    }
}

/// Interactive switch handler invoked by Tray left-click or `Ctrl+Alt+V`.
pub fn cycle_visual_mode_interactive() -> ControlPreferences {
    let prefs = control::cycle_visual_mode();
    sync_visual_mode_feedback(&prefs, true);
    prefs
}

/// Interactive mode setter invoked by Tray context menu or MCP `human` / `pointer_control`.
pub fn apply_visual_mode_interactive(mode: control::VisualMode) -> ControlPreferences {
    let prefs = control::set_visual_mode(mode);
    sync_visual_mode_feedback(&prefs, true);
    prefs
}

pub fn sync_visual_mode_feedback(prefs: &ControlPreferences, announce: bool) {
    #[cfg(windows)]
    if let Some(hud) = passive_hud() {
        if let Some(ambient) = &hud.ambient {
            ambient.refresh_mode();
            if !prefs.visual_mode.shows_border() {
                ambient.hide_border();
            } else if announce {
                ambient.pulse(crate::ambient_hud::AmbientPhase::Active);
            }
        }
        if let Some(cursor) = &hud.cursor {
            if !(prefs.visual_cursor && prefs.visual_mode.shows_cursor()) {
                cursor.hide();
            } else if announce {
                if let Some((x, y)) = crate::input::cursor_position()
                    .ok()
                    .or_else(fallback_virtual_xy)
                {
                    cursor.show_at(x, y, prefs.visual_mode.label_zh());
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (prefs, announce);
    refresh_bar();
}

/// Returns the process-wide supervision hub, creating it on first call.
///
/// `None` when supervision was not requested (`enabled == false`), the env
/// kill-switch is set, or the platform has no interactive desktop. Subsequent
/// calls reuse the existing bar — it is deliberately NOT bound to one task.
pub fn ensure(enabled: bool, task: &str, max_steps: usize) -> Option<Arc<Supervision>> {
    if let Some(existing) = current_hub() {
        existing.begin_task(task, max_steps);
        return Some(existing);
    }

    if !enabled
        || EXPLICITLY_DISABLED.load(Ordering::Relaxed)
        || !supervise_env_enabled()
        || control::current_policy() == ControlPolicy::Unrestricted
    {
        return None;
    }

    #[cfg(windows)]
    {
        let sup = create(task, max_steps, MountKind::Explicit);
        if let Ok(mut hub) = HUB.lock() {
            *hub = Some(sup.clone());
        }
        Some(sup)
    }
    #[cfg(not(windows))]
    {
        let _ = (task, max_steps);
        None
    }
}

/// Lazily mounts the supervision hub (hooks + hotkeys) and passive visual HUD
/// before direct desktop input actions. The legacy full-width bar is kept
/// dormant: ordinary desktop/MCP actions use the zero-obstruction HUD, and the
/// bar only appears when explicitly enabled by `--supervise`, recording,
/// `Ctrl+Alt+O`, or the tray menu.
pub fn ensure_for_input() -> Option<Arc<Supervision>> {
    if let Some(existing) = current_hub() {
        return Some(existing);
    }
    if EXPLICITLY_DISABLED.load(Ordering::Relaxed)
        || !supervise_env_enabled()
        || control::current_policy() == ControlPolicy::Unrestricted
    {
        return None;
    }
    #[cfg(windows)]
    {
        let sup = create("", 0, MountKind::InputOnly);
        if let Ok(mut hub) = HUB.lock() {
            *hub = Some(sup.clone());
        }
        Some(sup)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Process-wide access for the hotkey pump: `Ctrl+Alt+O` toggles supervision
/// even when no task is running. No-op when supervision was never created.
pub fn toggle_supervision() {
    if let Some(sup) = current_hub() {
        if sup.enabled.load(Ordering::Relaxed) {
            sup.disable();
        } else {
            sup.enable();
        }
    }
}

/// Whether takeover hooks should act on genuine human input. Hooks call this
/// so the ⏻ button (or `Unrestricted` policy) stands down cleanly.
pub fn supervision_enabled() -> bool {
    if control::current_policy() == ControlPolicy::Unrestricted {
        return false;
    }
    current_hub()
        .map(|sup| sup.enabled.load(Ordering::Relaxed))
        .unwrap_or(false)
}

pub fn current_owner() -> ControlOwner {
    global_state().owner()
}

pub fn is_manual_hold() -> bool {
    global_state().is_manual_hold()
}

pub fn set_owner(owner: ControlOwner) -> ControlOwner {
    let state = global_state();
    match owner {
        ControlOwner::Human => {
            state.hand_to_human();
            hide_cursor_overlay();
        }
        ControlOwner::Agent => state.hand_to_agent(),
    }
    refresh_bar();
    state.owner()
}

pub fn toggle_control_owner() -> ControlOwner {
    let owner = global_state().toggle_control_owner();
    if owner == ControlOwner::Human {
        hide_cursor_overlay();
    }
    refresh_bar();
    owner
}

pub fn toggle_teach_mode() -> ControlPreferences {
    let prefs = control::toggle_teach_mode();
    if !(prefs.motion == control::PointerMotion::Smooth && prefs.visual_cursor) {
        hide_cursor_overlay();
    }
    refresh_bar();
    prefs
}

/// Lazily mounts the supervision hub & low-level hooks when starting a demo recording.
/// Even under `--no-supervise` / `Unrestricted`, mounts the lightweight hook listener
/// without spawning overlays or enabling takeover interception so demo recording works.
pub fn ensure_for_recording() -> Option<Arc<Supervision>> {
    if let Some(existing) = current_hub() {
        if !EXPLICITLY_DISABLED.load(Ordering::Relaxed)
            && control::current_policy() != ControlPolicy::Unrestricted
        {
            existing.enable();
        }
        return Some(existing);
    }
    if EXPLICITLY_DISABLED.load(Ordering::Relaxed)
        || !supervise_env_enabled()
        || control::current_policy() == ControlPolicy::Unrestricted
    {
        #[cfg(windows)]
        {
            if !RECORDING_HOOKS_MOUNTED.swap(true, Ordering::AcqRel) {
                crate::takeover::spawn_takeover_shared(global_state().clone());
            }
        }
        return None;
    }
    #[cfg(windows)]
    {
        let sup = create("", 0, MountKind::Explicit);
        if let Ok(mut hub) = HUB.lock() {
            *hub = Some(sup.clone());
        }
        Some(sup)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Start human demonstration recording, handing desktop control lease to the human operator.
pub fn start_recording(name: Option<&str>) -> Result<crate::recorder::RecorderStatus> {
    let _ = ensure_for_recording();
    if !EXPLICITLY_DISABLED.load(Ordering::Relaxed)
        && control::current_policy() != ControlPolicy::Unrestricted
    {
        let _ = set_owner(ControlOwner::Human);
    }
    let status = crate::recorder::start_recording(name)?;
    refresh_bar();
    Ok(status)
}

/// Stop active human demonstration recording and refresh the supervision bar.
pub fn stop_recording() -> Result<crate::recorder::RecordedSession> {
    let res = crate::recorder::stop_recording();
    refresh_bar();
    res
}

/// Toggle human demonstration recording (`Ctrl+Alt+R` / `[● 录制]`/`[■ 停止]`).
pub fn toggle_recording() -> Result<crate::recorder::RecorderStatus> {
    if crate::recorder::is_recording() {
        let _ = stop_recording()?;
        Ok(crate::recorder::recorder_status())
    } else {
        start_recording(None)
    }
}

pub fn sync_policy_settings() {
    let prefs = control::current_prefs();
    global_state().set_idle_auto_resume_ms(prefs.auto_resume_ms);
    if prefs.policy == ControlPolicy::Unrestricted {
        hide_cursor_overlay();
        if let Some(sup) = current_hub() {
            sup.disable();
        }
    } else if prefs.policy == ControlPolicy::ManualSwitch && global_state().is_paused() {
        global_state().hand_to_human();
    }
    refresh_bar();
}

pub fn set_bar_visible(show: bool) {
    if show {
        EXPLICITLY_DISABLED.store(false, Ordering::Relaxed);
        if let Some(sup) = current_hub() {
            sup.enable();
        } else {
            #[cfg(windows)]
            {
                let sup = create("", 0, MountKind::Explicit);
                if let Ok(mut hub) = HUB.lock() {
                    *hub = Some(sup);
                }
            }
        }
    } else if let Some(sup) = current_hub() {
        sup.disable();
    } else {
        hide_cursor_overlay();
    }
    refresh_bar();
}

pub fn is_bar_visible() -> bool {
    current_hub()
        .map(|sup| sup.visible.load(Ordering::Relaxed))
        .unwrap_or(false)
}

pub fn is_hub_active() -> bool {
    current_hub().is_some()
}

/// Gate checked before agent input injection to guarantee AI and human never fight over input.
pub fn check_agent_control() -> Result<()> {
    if control::current_policy() == ControlPolicy::Unrestricted {
        return Ok(());
    }
    let state = global_state();
    if state.is_stopped() {
        return Err(Error::Input(
            "control_stopped_by_human: supervision was stopped by human takeover; reset task or call pointer_control(action=\"acquire\")".into(),
        ));
    }
    if state.is_paused() {
        return Err(Error::Input(
            "control_held_by_human: human holds desktop input control; click [人工控]/[AI 控], press Ctrl+Alt+M, or call pointer_control(action=\"acquire\")".into(),
        ));
    }
    Ok(())
}

/// Fast non-blocking check used mid-glide to abort smooth motion immediately on human takeover.
pub fn is_agent_interrupted() -> bool {
    if control::current_policy() == ControlPolicy::Unrestricted {
        return false;
    }
    let state = global_state();
    state.is_paused() || state.is_stopped()
}

pub fn refresh_bar() {
    #[cfg(windows)]
    if let Some(sup) = current_hub() {
        if let Some(bar) = &sup.bar {
            bar.refresh();
        }
    }
}

pub fn hide_cursor_overlay() {
    #[cfg(windows)]
    if let Some(hud) = PASSIVE_HUD.get() {
        if let Some(cursor) = &hud.cursor {
            cursor.hide();
        }
    }
}

pub fn notify_action_start(label: &str, at: Option<(i32, i32)>) {
    if let Some((x, y)) = at {
        remember_virtual_xy(x, y);
    }
    if let Some(sup) = current_hub() {
        sup.set_action_executing(true);
        #[cfg(windows)]
        if let Some(bar) = &sup.bar {
            if !label.is_empty() {
                bar.update(0, 0, label);
            }
        }
    }
    #[cfg(windows)]
    if control::current_visual_mode() != control::VisualMode::Off {
        if let Some(hud) = passive_hud() {
            if control::visual_border_enabled() {
                if let Some(ambient) = &hud.ambient {
                    ambient.pulse(crate::ambient_hud::AmbientPhase::Active);
                }
            }
            if control::visual_cursor_enabled() {
                if let Some(cursor) = &hud.cursor {
                    if let Some((x, y)) = at.or_else(fallback_virtual_xy) {
                        if label.starts_with('⌨') {
                            cursor.trigger_ripple(x, y, RippleKind::Keyboard, label);
                        } else {
                            cursor.show_at(x, y, label);
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (label, at);
}

#[cfg(any(windows, test))]
fn should_animate_flight(
    from: Option<(i32, i32)>,
    to: (i32, i32),
    motion: control::PointerMotion,
) -> Option<(i32, i32)> {
    if motion != control::PointerMotion::Instant {
        return None;
    }
    let from = from?;
    let dist = (to.0 - from.0).abs().saturating_add((to.1 - from.1).abs());
    (dist > 8).then_some(from)
}

/// Notify passive visual HUD of a background UIA control action or perception pulse
/// without moving the user's physical hardware mouse.
pub fn notify_uia_action(label: &str, at: Option<(i32, i32)>, kind: RippleKind) {
    #[cfg(windows)]
    let from = fallback_virtual_xy();
    if let Some((x, y)) = at {
        remember_virtual_xy(x, y);
    }
    #[cfg(windows)]
    {
        if let Some(sup) = current_hub() {
            if let Some(bar) = &sup.bar {
                if !label.is_empty() {
                    bar.update(0, 0, label);
                }
            }
        }
        if control::current_visual_mode() != control::VisualMode::Off {
            if let Some(hud) = passive_hud() {
                if control::visual_border_enabled() {
                    if let Some(ambient) = &hud.ambient {
                        ambient.pulse(crate::ambient_hud::AmbientPhase::Active);
                    }
                }
                if control::visual_cursor_enabled() {
                    if let Some(cursor) = &hud.cursor {
                        if let Some((x, y)) = at.or(from) {
                            if let Some(start) =
                                should_animate_flight(from, (x, y), control::current_prefs().motion)
                            {
                                cursor.animate_action(start, (x, y), kind, label, 160);
                            } else {
                                cursor.trigger_ripple(x, y, kind, label);
                            }
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (label, at, kind);
}

/// Pulse the 4-edge aurora border in warm amber when AI pauses for human confirmation/2FA.
pub fn notify_waiting_human(label: &str) {
    #[cfg(windows)]
    if control::current_visual_mode() != control::VisualMode::Off {
        if let Some(hud) = passive_hud() {
            if control::visual_border_enabled() {
                if let Some(ambient) = &hud.ambient {
                    ambient.pulse(crate::ambient_hud::AmbientPhase::WaitingHuman);
                }
            }
            if control::visual_cursor_enabled() {
                if let Some(cursor) = &hud.cursor {
                    if let Some((x, y)) = fallback_virtual_xy() {
                        cursor.show_at(x, y, label);
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = label;
}

pub fn notify_cursor_step(x: i32, y: i32) {
    remember_virtual_xy(x, y);
    #[cfg(windows)]
    if control::visual_cursor_enabled() {
        if let Some(hud) = passive_hud() {
            if let Some(cursor) = &hud.cursor {
                cursor.move_to(x, y);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (x, y);
}

pub fn notify_click_ripple(x: i32, y: i32, kind: RippleKind, label: &str) {
    #[cfg(windows)]
    let from = fallback_virtual_xy();
    remember_virtual_xy(x, y);
    #[cfg(windows)]
    if control::current_visual_mode() != control::VisualMode::Off {
        if let Some(hud) = passive_hud() {
            if control::visual_border_enabled() {
                if let Some(ambient) = &hud.ambient {
                    ambient.pulse(crate::ambient_hud::AmbientPhase::Active);
                }
            }
            if control::visual_cursor_enabled() {
                if let Some(cursor) = &hud.cursor {
                    if let Some(start) =
                        should_animate_flight(from, (x, y), control::current_prefs().motion)
                    {
                        cursor.animate_action(start, (x, y), kind, label, 160);
                    } else {
                        cursor.trigger_ripple(x, y, kind, label);
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (x, y, kind, label);
}

pub fn notify_action_end() {
    if let Some(sup) = current_hub() {
        sup.set_action_executing(false);
    }
    if control::current_prefs().auto_release_after_action {
        let _ = set_owner(ControlOwner::Human);
    }
}

/// The bar's ⏻ button: supervision off (pure background). The bar hides and
/// the hooks stand down; `Ctrl+Alt+O` is the way back.
pub fn turn_off() {
    if let Some(sup) = current_hub() {
        sup.disable();
    }
}

/// The bar's ✕ button: graceful end. The takeover state flips to `STOPPED`
/// and the quit flag rises; the runner finishes the current step, writes its
/// audit trail and returns — the process then exits on its own.
pub fn request_quit() {
    if let Some(sup) = current_hub() {
        sup.quit.store(true, Ordering::Relaxed);
        sup.state.stop();
    }
}

#[cfg(windows)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum MountKind {
    /// Explicit supervision / recording / show-bar request: bar starts visible.
    Explicit,
    /// Implicit mount triggered by an ordinary desktop input action: keep the
    /// legacy bar hidden so only the passive click-through HUD is shown.
    InputOnly,
}

#[cfg(windows)]
impl MountKind {
    fn starts_active(self) -> bool {
        matches!(self, Self::Explicit)
    }
}

#[cfg(windows)]
fn create(task: &str, max_steps: usize, mount: MountKind) -> Arc<Supervision> {
    let state = global_state().clone();
    state.set_idle_auto_resume_ms(control::current_prefs().auto_resume_ms);
    let initially_active = mount.starts_active();
    // InputOnly keeps both flags false until an explicit enable/show-bar call.
    let enabled = Arc::new(AtomicBool::new(initially_active));
    let visible = Arc::new(AtomicBool::new(initially_active));
    let quit = Arc::new(AtomicBool::new(false));
    let action = Arc::new(AtomicBool::new(false));
    // Hooks first so the very first human keystroke is already observed when
    // the bar appears; the bar & cursor overlay threads live for the process.
    if !RECORDING_HOOKS_MOUNTED.swap(true, Ordering::AcqRel) {
        crate::takeover::spawn_takeover_shared(state.clone());
    }
    let bar = crate::overlay::WindowsBar::start(
        task,
        max_steps,
        state.clone(),
        visible.clone(),
        action.clone(),
    );
    let _ = passive_hud();
    Arc::new(Supervision {
        state,
        enabled,
        visible,
        quit,
        action,
        bar,
    })
}

impl Supervision {
    /// Per-task reset: a fresh run always starts visible, enabled and running.
    /// This is what lets the bar outlive tasks — each task reuses the same one.
    pub fn begin_task(&self, task: &str, max_steps: usize) {
        EXPLICITLY_DISABLED.store(false, Ordering::Relaxed);
        self.quit.store(false, Ordering::Relaxed);
        self.enabled.store(true, Ordering::Relaxed);
        self.visible.store(true, Ordering::Relaxed);
        self.action.store(false, Ordering::Relaxed);
        self.state.reset_running();
        #[cfg(windows)]
        if let Some(bar) = &self.bar {
            bar.begin_task(task, max_steps);
        }
        #[cfg(not(windows))]
        let _ = (task, max_steps);
    }

    /// Task over: the bar stays up in standby (it is not bound to the task),
    /// unless ✕ was pressed — then it hides while the process winds down.
    pub fn end_task(&self, summary: &str) {
        #[cfg(windows)]
        if let Some(bar) = &self.bar {
            if self.quit.load(Ordering::Relaxed) {
                self.visible.store(false, Ordering::Relaxed);
            }
            bar.end_task(summary);
        }
        #[cfg(not(windows))]
        let _ = summary;
    }

    /// Feeds the current step into the bar display.
    pub fn update(&self, step: usize, max_steps: usize, status: &str) {
        #[cfg(windows)]
        if let Some(bar) = &self.bar {
            bar.update(step, max_steps, status);
        }
        #[cfg(not(windows))]
        let _ = (step, max_steps, status);
    }

    /// Blocks while the human is in control; false when stopped/quit — the
    /// runner should wind the task down and write its audit trail.
    pub fn wait_gate(&self) -> bool {
        if self.quit.load(Ordering::Relaxed) {
            return false;
        }
        loop {
            match self.state.status() {
                crate::takeover::RUNNING => return true,
                crate::takeover::STOPPED => return false,
                _ => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }

    pub fn quit_requested(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }

    /// Agent input actions must land on real targets even if they fall under
    /// the bar: flip click-through on while executing, back off afterwards.
    pub fn set_action_executing(&self, executing: bool) {
        self.action.store(executing, Ordering::Relaxed);
    }

    /// ⏻ off: pure background. Hooks stand down, a paused agent resumes, the
    /// supervision bar hides. `Ctrl+Alt+O` (or the next supervised task) brings it back.
    pub fn disable(&self) {
        self.enabled.store(false, Ordering::Relaxed);
        self.visible.store(false, Ordering::Relaxed);
        // A paused agent must not stay parked just because the bar went away.
        self.state.resume_running();
    }

    /// Back on (hotkey fallback / next supervised task).
    pub fn enable(&self) {
        EXPLICITLY_DISABLED.store(false, Ordering::Relaxed);
        self.enabled.store(true, Ordering::Relaxed);
        self.visible.store(true, Ordering::Relaxed);
    }
}

/// Parse `CUA_HUB_SUPERVISE`. Defaults to `true` on desktop environments.
/// Setting `0`/`false`/`off`/`no` acts as an absolute kill-switch.
pub fn supervise_env_enabled() -> bool {
    parse_supervise_env(std::env::var("CUA_HUB_SUPERVISE").ok().as_deref())
}

/// Pure helper to parse the environment variable value string.
pub fn parse_supervise_env(raw: Option<&str>) -> bool {
    match raw {
        Some(v) => {
            let s = v.trim().to_ascii_lowercase();
            !matches!(s.as_str(), "0" | "false" | "off" | "no")
        }
        None => true,
    }
}

/// Where the bar position persists across process restarts.
pub fn position_path() -> Option<PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|base| PathBuf::from(base).join("cua-hub").join("bar_position.txt"))
}

/// Parse the persisted `"x,y"` line. Pure, testable.
pub fn parse_position(raw: &str) -> Option<(i32, i32)> {
    let s = raw.trim();
    let (x, y) = s.split_once(',')?;
    let x: i32 = x.trim().parse().ok()?;
    let y: i32 = y.trim().parse().ok()?;
    Some((x, y))
}

/// Format the persisted `"x,y"` line. Pure, testable.
pub fn format_position(x: i32, y: i32) -> String {
    format!("{x},{y}")
}

/// Keep the bar on screen even if the monitor layout shrank since the last
/// run. Pure, testable: clamps `(x, y)` so the whole bar stays visible.
pub fn clamp_position(
    x: i32,
    y: i32,
    bar_w: i32,
    bar_h: i32,
    screen_w: i32,
    screen_h: i32,
) -> (i32, i32) {
    let max_x = (screen_w - bar_w).max(0);
    let max_y = (screen_h - bar_h).max(0);
    (x.clamp(0, max_x), y.clamp(0, max_y))
}

/// Loads the position persisted by a previous run, if any.
pub fn load_saved_position() -> Option<(i32, i32)> {
    let path = position_path()?;
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| parse_position(&text))
}

/// Persists the bar position so the next run restores it (③ 位置持久化).
pub fn persist_position(x: i32, y: i32) {
    let Some(path) = position_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format_position(x, y));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn implicit_input_mount_keeps_legacy_bar_dormant_until_explicit_enable() {
        assert!(
            !MountKind::InputOnly.starts_active(),
            "ordinary desktop/MCP input must not auto-show the legacy long bar"
        );
        assert!(
            MountKind::Explicit.starts_active(),
            "--supervise / recording / explicit show-bar still shows it"
        );
    }

    #[test]
    fn parse_supervise_env_defaults_to_enabled() {
        assert!(parse_supervise_env(None), "default is enabled");
        assert!(!parse_supervise_env(Some("0")));
        assert!(!parse_supervise_env(Some("false")));
        assert!(!parse_supervise_env(Some("off")));
        assert!(!parse_supervise_env(Some("no")));
        assert!(parse_supervise_env(Some("1")));
        assert!(parse_supervise_env(Some(" true ")));
        assert!(parse_supervise_env(Some("ON")));
    }

    #[test]
    fn position_round_trips() {
        assert_eq!(parse_position("120,48"), Some((120, 48)));
        assert_eq!(parse_position(" 7 , 9 "), Some((7, 9)));
        assert_eq!(parse_position("nope"), None);
        assert_eq!(parse_position("1"), None);
        assert_eq!(format_position(12, 34), "12,34");
        let parsed = parse_position(&format_position(1920, 1080));
        assert_eq!(parsed, Some((1920, 1080)));
    }

    #[test]
    fn clamped_position_keeps_bar_on_screen() {
        // Screen shrank since last run: bar must stay fully visible.
        assert_eq!(
            clamp_position(5000, 5000, 380, 46, 1920, 1080),
            (1540, 1034)
        );
        assert_eq!(clamp_position(-50, -50, 380, 46, 1920, 1080), (0, 0));
        assert_eq!(clamp_position(100, 100, 380, 46, 1920, 1080), (100, 100));
        // Degenerate tiny screen: never negative.
        assert_eq!(clamp_position(10, 10, 380, 46, 100, 20), (0, 0));
    }

    #[test]
    fn should_animate_flight_only_on_instant_motion_and_distance_over_8px() {
        use crate::control::PointerMotion;
        assert_eq!(
            should_animate_flight(Some((100, 100)), (105, 103), PointerMotion::Instant),
            None,
            "manhattan distance 8px should fall back to ripple"
        );
        assert_eq!(
            should_animate_flight(Some((100, 100)), (105, 104), PointerMotion::Instant),
            Some((100, 100)),
            "manhattan distance 9px in Instant mode should animate flight"
        );
        assert_eq!(
            should_animate_flight(Some((100, 100)), (400, 300), PointerMotion::Smooth),
            None,
            "Smooth mode already moves visibly and should not trigger flight"
        );
        assert_eq!(
            should_animate_flight(None, (400, 300), PointerMotion::Instant),
            None,
            "without prior virtual cursor position, fall back to ripple"
        );
    }

    #[test]
    fn control_lease_blocks_agent_when_human_and_respects_unrestricted() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join("cua-hub-test-supervise-prefs.json");
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        global_state().reset_running();

        assert!(check_agent_control().is_ok());
        assert_eq!(set_owner(ControlOwner::Human), ControlOwner::Human);
        assert!(is_manual_hold());
        let err = check_agent_control().unwrap_err().to_string();
        assert!(err.contains("control_held_by_human"), "{err}");

        // Unrestricted policy bypasses the gate even if paused.
        control::update_prefs(|p| p.policy = ControlPolicy::Unrestricted, false);
        assert!(check_agent_control().is_ok());

        // Switching back to ManualSwitch re-enforces gate until Agent reacquires.
        control::update_prefs(|p| p.policy = ControlPolicy::ManualSwitch, false);
        assert!(check_agent_control().is_err());
        assert_eq!(set_owner(ControlOwner::Agent), ControlOwner::Agent);
        assert!(check_agent_control().is_ok());

        // auto_release_after_action hands control to human upon notify_action_end().
        control::update_prefs(|p| p.auto_release_after_action = true, false);
        notify_action_end();
        assert_eq!(current_owner(), ControlOwner::Human);
        assert!(check_agent_control().is_err());

        global_state().reset_running();
        control::reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
        let _ = std::fs::remove_file(&tmp);
    }
}
