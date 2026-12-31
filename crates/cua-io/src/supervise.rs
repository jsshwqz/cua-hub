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

/// Synchronously remove the passive system tray icon before process exit.
/// Bounded wait so a stuck HUD thread can never hang shutdown.
pub fn shutdown_passive_visual_hud() {
    #[cfg(windows)]
    {
        if let Some(hud) = passive_hud() {
            if let Some(ref ambient) = hud.ambient {
                ambient.shutdown();
            }
        }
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
/// before direct desktop input actions — also called at serve startup so hooks are live
/// even with `--no-supervise` (which hides the legacy bar, not human-input hooks). The legacy full-width bar is kept
/// dormant: ordinary desktop/MCP actions use the zero-obstruction HUD, and the
/// bar only appears when explicitly enabled by `--supervise`, recording,
/// `Ctrl+Alt+O`, or the tray menu.
pub fn ensure_for_input() -> Option<Arc<Supervision>> {
    if let Some(existing) = current_hub() {
        return Some(existing);
    }
    // --no-supervise only keeps the legacy bar hidden; human-input hooks and manual hotkeys
    // must remain live so the operator can always seize the mouse back from AI — in EVERY
    // policy, including `Unrestricted`. Under `Unrestricted` the InputOnly mount keeps the
    // bar hidden and `supervision_enabled()` stays false (no automatic physical preemption),
    // while manual hotkeys (`Ctrl+Alt+M` / `Ctrl+Alt+P`) and `manual_hold` gates stay live.
    if !supervise_env_enabled() {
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
    sync_global_from_prefs();
    global_state().owner()
}

pub fn is_manual_hold() -> bool {
    sync_global_from_prefs();
    global_state().is_manual_hold()
}

/// True when the human explicitly locked input via a physical control-switch hotkey.
/// Synchronized via shared `control_prefs.json` (`operator_hold`) so MCP processes
/// can refuse to unlock a lock they did not create.
pub fn is_operator_hold() -> bool {
    let _g = lock_lease_local();
    sync_global_from_prefs_locked();
    control::current_prefs().operator_hold
}

pub fn set_owner(owner: ControlOwner) -> ControlOwner {
    // Programmatic/UI hand-back always clears operator_hold. Only the physical
    // hotkey entry (`handle_control_switch_hotkey`) passes `operator_hold = true`.
    set_owner_with_operator(owner, false)
}

fn set_owner_with_operator(owner: ControlOwner, operator_hold: bool) -> ControlOwner {
    {
        let _g = lock_lease_local();
        let state = global_state();
        match owner {
            ControlOwner::Human => {
                state.set_handback_grace(0);
                state.hand_to_human();
                if state.is_stopped() {
                    // Explicit switch to human leaves STOPPED and enters human manual pause.
                    state.apply_shared_lease(true, true, false);
                }
            }
            ControlOwner::Agent => {
                // Explicit hand-back to AI clears human stop lock so AI is genuinely allowed to act.
                if state.is_stopped() {
                    state.reset_running();
                }
                state.hand_to_agent();
                // 1.5s grace on physical mouse-move so moving the mouse away from `[交还AI]` / releasing Ctrl+Alt+M
                // doesn't immediately re-lock human before AI can start.
                state.set_handback_grace(crate::takeover::now_ms().saturating_add(1500));
            }
        }
        // Persist while still holding the lease lock so a concurrent sync timer cannot
        // observe stale disk state and overwrite our fresh local state before write.
        persist_global_lease_locked_mode(true, Some(operator_hold));
    }
    if owner == ControlOwner::Human {
        hide_cursor_overlay();
    }
    refresh_bar();
    owner
}

pub fn toggle_control_owner() -> ControlOwner {
    let target = {
        let _g = lock_lease_local();
        sync_global_from_prefs_locked();
        let st = global_state();
        if st.is_manual_hold() || st.is_paused() || st.is_stopped() {
            ControlOwner::Agent
        } else {
            ControlOwner::Human
        }
    };
    set_owner(target)
}

pub fn toggle_teach_mode() -> ControlPreferences {
    let prefs = control::toggle_teach_mode();
    if !(prefs.motion == control::PointerMotion::Smooth && prefs.visual_cursor) {
        hide_cursor_overlay();
    } else {
        show_teach_mode_confirmation();
    }
    refresh_bar();
    prefs
}

/// Briefly shows the AI cursor halo with a teach-mode caption at the current cursor position
/// so toggling `[极速]` -> `[教学]` gives immediate visible feedback even while AI is idle.
/// The overlay auto-hides itself after ~2.9s via `STANDBY_HIDE_MS`.
pub fn show_teach_mode_confirmation() {
    #[cfg(windows)]
    if control::visual_cursor_enabled() {
        if let Some(hud) = passive_hud() {
            if let Some(cursor) = &hud.cursor {
                let mut pt = windows::Win32::Foundation::POINT::default();
                if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.is_ok()
                {
                    cursor.show_at(pt.x, pt.y, "教学模式 · 平滑移动已开启");
                }
            }
        }
    }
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

/// Reloads shared `control_prefs.json` lease flags into this process's `TakeoverState`.
/// `owner`/`manual_hold` live in memory per process unless persisted; syncing here makes
/// every cua-hub process (HTTP daemon, bridge stdio child, per-client stdio child) obey
/// the same human lease within milliseconds.
fn lease_local_mutex() -> &'static std::sync::Mutex<()> {
    static M: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    M.get_or_init(|| std::sync::Mutex::new(()))
}

fn lock_lease_local() -> std::sync::MutexGuard<'static, ()> {
    lease_local_mutex()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

// Inner helpers assume caller holds `lease_local_mutex()` (`lock_lease_local()`).
// Lock hierarchy everywhere: lease_local_mutex -> prefs_mutex (never the reverse).
type SyncedLeaseSnapshot = Option<(Option<std::path::PathBuf>, bool, bool, bool, u64)>;

fn last_lease_synced() -> &'static std::sync::Mutex<SyncedLeaseSnapshot> {
    static S: std::sync::OnceLock<std::sync::Mutex<SyncedLeaseSnapshot>> =
        std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(None))
}

fn remember_synced_lease(mh: bool, paused: bool, stopped: bool, grace_until: u64) {
    let mut g = last_lease_synced()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    *g = Some((control::prefs_path(), mh, paused, stopped, grace_until));
}

fn sync_global_from_prefs_locked() {
    control::refresh_prefs_if_disk_changed();
    let p = control::current_prefs();
    let st = global_state();
    st.apply_shared_lease(p.manual_hold, p.control_paused, p.control_stopped);
    st.set_handback_grace(p.handback_until_ms);
    if p.last_human_ms > st.last_human_ms() {
        st.set_last_human_ms(p.last_human_ms);
    }
    remember_synced_lease(
        st.is_manual_hold(),
        st.is_paused(),
        st.is_stopped(),
        st.handback_grace_until(),
    );
}

fn persist_global_lease_locked_mode(force: bool, operator_hold_override: Option<bool>) {
    let st = global_state();
    let mh = st.is_manual_hold();
    let paused = st.is_paused();
    let stopped = st.is_stopped();
    // Compare with the lease we last persisted/synced for this exact prefs path (not stale cached prefs).
    // Mouse-move idle updates only touch `last_human` and therefore never trigger a disk write.
    let grace_until = st.handback_grace_until();
    let key = (control::prefs_path(), mh, paused, stopped, grace_until);
    let already_synced = {
        let g = last_lease_synced()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        g.as_ref() == Some(&key)
    };
    if force || operator_hold_override.is_some() || !already_synced {
        let last_human_ms = st.last_human_ms();
        let me = std::process::id();
        let started = control::process_started_ms();
        let now = crate::takeover::now_ms();
        control::update_prefs(
            move |p| {
                p.manual_hold = mh;
                p.control_paused = paused;
                p.control_stopped = stopped;
                p.handback_until_ms = grace_until;
                if let Some(oh) = operator_hold_override {
                    p.operator_hold = oh;
                }
                if last_human_ms > p.last_human_ms {
                    p.last_human_ms = last_human_ms;
                }
                // Record which process owns the shared human lease, so every other process
                // (HTTP daemon, bridge/stdin stdio children) can tell a live human lock from
                // one whose owner died mid-task. Diagnostics only — never auto-clears.
                if mh || paused || stopped {
                    if p.lease_owner_pid != me || p.lease_owner_started_ms != started {
                        p.lease_owner_pid = me;
                        p.lease_owner_started_ms = started;
                        p.lease_heartbeat_ms = now;
                    }
                } else {
                    p.lease_owner_pid = 0;
                    p.lease_owner_started_ms = 0;
                    p.lease_heartbeat_ms = 0;
                }
            },
            true,
        );
        remember_synced_lease(mh, paused, stopped, grace_until);
    }
}

/// Refreshes `lease_heartbeat_ms` roughly every 5 seconds while this process owns the shared
/// human lease, so `lease_health` can prove the lock owner is still alive. No-op for
/// processes that do not own the lease, so a stdio child never extends somebody else's lock.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn heartbeat_shared_lease() {
    let _g = lock_lease_local();
    let st = global_state();
    if !(st.is_manual_hold() || st.is_paused() || st.is_stopped()) {
        return;
    }
    let prefs = control::current_prefs();
    if prefs.lease_owner_pid != std::process::id() {
        return;
    }
    let now = crate::takeover::now_ms();
    if now.saturating_sub(prefs.lease_heartbeat_ms) < 5000 {
        return;
    }
    control::update_prefs(move |p| p.lease_heartbeat_ms = now, true);
}

/// `true` when the OS still has a live process with this PID.
/// Does `pid` still denote the *same* process that wrote the lease?
///
/// A dead pid alone is not enough on Windows: the number is recycled aggressively, so an
/// unrelated process can inherit it and make an orphaned human lock look healthy. We therefore
/// also compare the live process creation time against `lease_owner_started_ms` when the writer
/// recorded one (tolerance 2 s for clock/rounding skew).
fn process_matches_owner(pid: u32, owner_started_ms: u64) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const STILL_ACTIVE: u32 = 259;
        const FILETIME_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => {
                    let mut code = 0u32;
                    let mut alive =
                        GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE;
                    if alive && owner_started_ms != 0 {
                        let mut created = windows::Win32::Foundation::FILETIME::default();
                        let mut exited = windows::Win32::Foundation::FILETIME::default();
                        let mut kernel = windows::Win32::Foundation::FILETIME::default();
                        let mut user = windows::Win32::Foundation::FILETIME::default();
                        if GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user)
                            .is_ok()
                        {
                            let ft = ((created.dwHighDateTime as u64) << 32)
                                | created.dwLowDateTime as u64;
                            if ft > FILETIME_UNIX_EPOCH_100NS {
                                let start_ms = (ft - FILETIME_UNIX_EPOCH_100NS) / 10_000;
                                let drift = start_ms.abs_diff(owner_started_ms);
                                if drift > 2_000 {
                                    alive = false;
                                }
                            }
                        }
                    }
                    let _ = CloseHandle(h);
                    alive
                }
                // ERROR_INVALID_PARAMETER is exactly "no such process". Access denied instead
                // still proves the process object exists, so we must not call it dead.
                Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = owner_started_ms;
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = owner_started_ms;
        // No cheap portable probe: never claim the owner is dead on other platforms.
        true
    }
}

/// Honest cross-process lease diagnostics for `pointer_control status`.
///
/// It never changes the lease: a human lock is only ever cleared by a physical hotkey, the
/// control bar, or the tray. When the owning process died mid-task the operator instead gets
/// `stale_owner = true` plus the exact way out, instead of an unexplainable frozen desktop.
pub fn lease_health_report() -> serde_json::Value {
    let prefs = control::current_prefs();
    let active = prefs.manual_hold || prefs.control_paused || prefs.control_stopped;
    let now = crate::takeover::now_ms();
    let heartbeat_age = if prefs.lease_heartbeat_ms == 0 {
        None
    } else {
        Some(now.saturating_sub(prefs.lease_heartbeat_ms))
    };
    let owner_alive = prefs.lease_owner_pid != 0
        && process_matches_owner(prefs.lease_owner_pid, prefs.lease_owner_started_ms);
    // Only a dead owner PID is reported: an alive-but-quiet process may simply be idle (no MCP
    // call is touching the lease), and a false "your lock is orphaned" hint would be worse than
    // useless. `heartbeat_age_ms` stays informational.
    let stale_owner = active && prefs.lease_owner_pid != 0 && !owner_alive;
    let io = control::prefs_io_diag();
    let mut hints: Vec<String> = Vec::new();
    let exit_hint = {
        let hooks_ok = global_state().hooks_healthy();
        let report = crate::takeover::control_switch_hotkey_report(hooks_ok);
        report["recommended_control_switch"]
            .as_str()
            .unwrap_or("Ctrl+Alt+M")
            .to_string()
    };
    let heartbeat_text = match heartbeat_age {
        Some(ms) => format!("{ms} ms"),
        None => "unknown".to_string(),
    };
    if stale_owner {
        hints.push(format!(
            "human lease owner pid {} no longer exists (last heartbeat {} ago) but the lock is still active; press {} or click [交还AI]/tray to clear it - cua-hub never auto-clears a human lock",
            prefs.lease_owner_pid, heartbeat_text, exit_hint
        ));
    } else if active && prefs.lease_owner_pid == 0 {
        hints.push(format!(
            "a human lock/stop state is active but no owner process is recorded (written by an older cua-hub build); press {} or click [交还AI]/tray to clear it if you want AI back",
            exit_hint
        ));
    }
    if io.consecutive_write_failures >= 3 {
        hints.push(format!(
            "lease file writes are failing ({} consecutive); cross-process control state may not converge: {}",
            io.consecutive_write_failures,
            io.last_write_error.clone().unwrap_or_default()
        ));
    }
    serde_json::json!({
        "active": active,
        "manual_hold": prefs.manual_hold,
        "paused": prefs.control_paused,
        "stopped": prefs.control_stopped,
        "operator_hold": prefs.operator_hold,
        "owner_pid": prefs.lease_owner_pid,
        "owner_started_ms": prefs.lease_owner_started_ms,
        "heartbeat_age_ms": heartbeat_age,
        "owner_alive": owner_alive,
        "stale_owner": stale_owner,
        "hints": hints,
        "prefs_file": {
            "path": io.path.map(|p| p.to_string_lossy().to_string()),
            "last_write_error": io.last_write_error,
            "last_read_error": io.last_read_error,
            "write_retries": io.write_retries,
            "consecutive_write_failures": io.consecutive_write_failures,
            "last_good_write_ms": io.last_good_write_ms,
        },
    })
}

fn persist_global_lease_locked() {
    persist_global_lease_locked_mode(false, None);
}

fn force_persist_global_lease_locked() {
    persist_global_lease_locked_mode(true, None);
}

pub fn sync_global_from_prefs() {
    let _g = lock_lease_local();
    sync_global_from_prefs_locked();
}

/// Publishes local `TakeoverState` lease flags to shared `control_prefs.json` if changed.
/// Only writes to disk on actual state transitions (no per-keystroke write storm).
pub fn persist_global_lease() {
    let _g = lock_lease_local();
    force_persist_global_lease_locked();
}

/// Physical human keyboard/click input from WH_KEYBOARD_LL: mutate local state and publish
/// to shared prefs atomically under the lease mutex so background sync timers cannot revert it.
pub fn note_human_physical_input(ts: u64) {
    {
        let _g = lock_lease_local();
        global_state().note_human_input(ts);
        persist_global_lease_locked();
    }
}

/// Keyboard-specific physical input handler that avoids modifier pre-lock and
/// post-hotkey cross-process re-lock races.
pub fn note_human_physical_keyboard(
    vk: u32,
    ctrl_down: bool,
    alt_down: bool,
    ts: u64,
    last_local_hotkey_ms: u64,
) {
    if !supervision_enabled() {
        return;
    }
    {
        let _g = lock_lease_local();
        sync_global_from_prefs_locked();
        let st = global_state();
        if vk == 0x1B {
            st.note_physical_escape(ts);
        }
        let grace = st.handback_grace_until();
        if crate::takeover::should_keyboard_lock_human(
            vk,
            ctrl_down,
            alt_down,
            ts,
            last_local_hotkey_ms,
            grace,
        ) {
            st.note_human_input(ts);
            force_persist_global_lease_locked();
        }
    }
}

pub fn note_human_physical_escape(ts: u64) {
    {
        let _g = lock_lease_local();
        global_state().note_physical_escape(ts);
        persist_global_lease_locked();
    }
}

pub fn note_human_physical_mouse_move(x: i32, y: i32, ts: u64) {
    {
        let _g = lock_lease_local();
        sync_global_from_prefs_locked();
        let st = global_state();
        if control::current_policy() == ControlPolicy::ManualSwitch {
            let grace = st.handback_grace_until();
            // Under policy=manual, deliberate physical mouse movement locks Human even when AI is idle.
            // Persist ONLY on the transition into human hold (never on every mousemove while locked).
            if st.note_manual_switch_mouse_move(x, y, ts, grace) {
                force_persist_global_lease_locked();
            }
        } else {
            st.note_physical_mouse_move(x, y, ts);
            persist_global_lease_locked();
        }
    }
}

/// Idle tick from run_takeover_loop: sync shared lease and perform idle auto-resume
/// in one critical section (never auto-resumes an explicit shared manual_hold).
pub fn tick_auto_resume_shared() -> bool {
    let _g = lock_lease_local();
    sync_global_from_prefs_locked();
    if global_state().auto_resume_if_idle() {
        persist_global_lease_locked();
        true
    } else {
        false
    }
}

fn with_lease_mutex<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(windows)]
    {
        unsafe {
            use windows::core::PCWSTR;
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Threading::{
                CreateMutexW, ReleaseMutex, WaitForSingleObject,
            };
            let name: Vec<u16> = "Local\\CuaHubControlLeaseMutex\0".encode_utf16().collect();
            if let Ok(h) = CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
                let waited = WaitForSingleObject(h, 500);
                // WAIT_OBJECT_0 (0) or WAIT_ABANDONED (0x80) both grant ownership
                let owns = waited.0 == 0 || waited.0 == 0x80;
                let out = f();
                if owns {
                    let _ = ReleaseMutex(h);
                }
                let _ = CloseHandle(h);
                out
            } else {
                f()
            }
        }
    }
    #[cfg(not(windows))]
    {
        static M: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = M.lock().unwrap_or_else(|p| p.into_inner());
        f()
    }
}

fn run_deduped_hotkey(key: &str, f: impl FnOnce()) {
    with_lease_mutex(|| {
        let prefs = control::read_prefs_fresh();
        let now = crate::takeover::now_ms();
        // A single physical Ctrl+Alt+key press may be delivered to both WH_KEYBOARD_LL (in N
        // processes) and WM_HOTKEY. Collapse all deliveries inside a 350ms window to one action.
        if prefs.hotkey_dedupe_key == key && now.saturating_sub(prefs.hotkey_dedupe_ms) < 350 {
            return;
        }
        control::update_prefs(
            |p| {
                p.hotkey_dedupe_key = key.to_string();
                p.hotkey_dedupe_ms = now;
            },
            true,
        );
        f();
    });
}

pub fn handle_control_switch_hotkey() -> ControlOwner {
    run_deduped_hotkey("control_switch", || {
        if current_owner() == ControlOwner::Human {
            // Human pressed the control-switch hotkey again to hand back to AI.
            set_owner_with_operator(ControlOwner::Agent, false);
        } else {
            // Human pressed a physical takeover hotkey -> engage operator_hold so
            // AI-initiated MCP acquire/toggle cannot silently unlock it.
            set_owner_with_operator(ControlOwner::Human, true);
        }
    });
    current_owner()
}

pub fn handle_pause_hotkey() -> ControlOwner {
    run_deduped_hotkey("pause_resume", || {
        if global_state().is_paused() {
            set_owner(ControlOwner::Agent);
        } else {
            set_owner(ControlOwner::Human);
        }
    });
    current_owner()
}

pub fn handle_stop_hotkey() {
    run_deduped_hotkey("stop_task", || {
        {
            let _g = lock_lease_local();
            global_state().stop();
            global_state().apply_shared_lease(true, false, true);
            force_persist_global_lease_locked();
        }
        refresh_bar();
    });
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
        let _g = lock_lease_local();
        global_state().hand_to_human();
        force_persist_global_lease_locked();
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
    let unrestricted = control::current_policy() == ControlPolicy::Unrestricted;
    sync_global_from_prefs();
    let state = global_state();
    if state.is_stopped() {
        return Err(Error::Input(
            "control_stopped_by_human: supervision was stopped by human takeover. Stop issuing input and do not loop retries; wait for human hand-back via hotkey or [交还AI]/tray".into(),
        ));
    }
    // Human's explicit manual hold (Ctrl+Alt+M / fallbacks P, K, F9 / custom) is an escape
    // hatch and must block AI in EVERY policy (including `Unrestricted`). `Unrestricted`
    // only relaxes automatic (non-manual-hold) `PAUSED` states.
    if state.is_manual_hold() {
        if control::current_prefs().operator_hold {
            return Err(Error::Input(
                "control_held_by_human: human locked input via physical hotkey (operator_hold=true). AI is forbidden from calling pointer_control(acquire/toggle) — do NOT retry input. Tell the human to hand back via hotkey or [交还AI]/tray button".into(),
            ));
        }
        return Err(Error::Input(
            "control_held_by_human: human holds desktop input control; click [交还AI]/[切人工], press Ctrl+Alt+M (or fallback Ctrl+Alt+P/K/F9), or if this was an AI-initiated release call pointer_control(action=\"acquire\")".into(),
        ));
    }
    if !unrestricted && state.is_paused() {
        return Err(Error::Input(
            "control_held_by_human: human input detected (auto-yield pause); pause briefly before next action, click [交还AI], press Ctrl+Alt+M (or fallback Ctrl+Alt+P/K/F9), or call pointer_control(action=\"acquire\")".into(),
        ));
    }
    Ok(())
}

/// Fast non-blocking check used mid-glide to abort smooth motion immediately on human takeover.
pub fn is_agent_interrupted() -> bool {
    let unrestricted = control::current_policy() == ControlPolicy::Unrestricted;
    sync_global_from_prefs();
    let state = global_state();
    state.is_stopped() || state.is_manual_hold() || (!unrestricted && state.is_paused())
}

/// Runs an end-to-end human-takeover self-test using real `SendInput` keystrokes stamped
/// with a one-time cookie, so AI can verify the hook -> pump -> state-machine chain itself
/// without breaking the human-lock security model.
///
/// Safety rules:
/// - Refuses to run unless AI currently holds a clean `RUNNING` lease (never unlocks
///   a human manual_hold, pause, or stop).
/// - Immediately disarms the one-shot cookie once keystrokes are dispatched.
/// - Restores `ControlOwner::Agent` and releases any leftover modifier state afterwards.
pub fn run_self_test() -> serde_json::Value {
    #[cfg(not(windows))]
    {
        serde_json::json!({
            "ok": false,
            "action": "self_test",
            "supported": false,
            "message": "self_test requires Windows low-level keyboard hooks",
        })
    }
    #[cfg(windows)]
    {
        run_self_test_windows()
    }
}

#[cfg(windows)]
fn run_self_test_windows() -> serde_json::Value {
    use serde_json::json;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    // Make sure the hook + hotkey pump is mounted (InputOnly hides the bar; Unrestricted
    // keeps automatic preemption off while manual hotkeys and manual_hold gates stay live).
    let _ = ensure_for_input();
    let owner_before = current_owner();
    let before_hold = is_manual_hold();
    let before_paused = global_state().is_paused();
    let before_stopped = global_state().is_stopped();
    let hooks_ok = global_state().hooks_healthy();

    if before_hold || before_paused || before_stopped || owner_before != ControlOwner::Agent {
        return json!({
            "ok": false,
            "action": "self_test",
            "supported": true,
            "refused": true,
            "reason": "not_in_clean_agent_state",
            "message": "self_test only runs when AI holds a clean RUNNING lease so it never unlocks a human-held lock; call it while AI owns input",
            "owner_before": owner_before.as_str(),
            "manual_hold": before_hold,
            "hooks_healthy": hooks_ok,
            "hotkey_health": crate::takeover::control_switch_hotkey_report(hooks_ok),
        });
    }
    if !hooks_ok {
        return json!({
            "ok": false,
            "action": "self_test",
            "supported": true,
            "reason": "hooks_degraded",
            "hooks_healthy": false,
            "hotkey_health": crate::takeover::control_switch_hotkey_report(false),
        });
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let cookie = (nanos ^ (u64::from(std::process::id()) << 20) ^ 0x5E1F_7E57_C0DE_4242).max(1);

    let start = Instant::now();
    let mut send_error: Option<String> = None;
    if crate::takeover::arm_self_test_cookie(cookie) {
        if let Err(e) = crate::input::send_self_test_control_chord(0x4D, cookie) {
            send_error = Some(e.to_string());
        }
    } else {
        send_error = Some("failed to arm self-test cookie".to_string());
    }
    crate::takeover::disarm_self_test_cookie();

    // Poll for the pump thread to apply the switch to Human/manual_hold (up to 2s).
    let mut manual_hold_observed = false;
    let mut owner_after_press = owner_before;
    while start.elapsed() < Duration::from_millis(2000) {
        if is_manual_hold() {
            manual_hold_observed = true;
            owner_after_press = current_owner();
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    // Restore pre-test AI ownership no matter what, and clear any stray modifiers.
    set_owner(ControlOwner::Agent);
    crate::takeover::nudge_modifier_release();
    let restored_owner = current_owner();
    let state_restored = !is_manual_hold() && restored_owner == ControlOwner::Agent;

    // Hardening checks (read-only wrt the live lease): can the shared lease file actually be
    // written/read back atomically on this machine, and did our own low-level hook observe the
    // self-test chord we just injected? Both answer failures the old self_test could not.
    let lease_file_path = std::env::temp_dir().join(format!(
        "cua-hub-selftest-prefs-{}-{}.json",
        std::process::id(),
        nanos
    ));
    let probe_prefs = control::ControlPreferences {
        manual_hold: true,
        lease_owner_pid: std::process::id(),
        ..control::ControlPreferences::default()
    };
    let lease_write = control::write_prefs_to_path(&lease_file_path, &probe_prefs);
    let lease_roundtrip = lease_write
        .as_ref()
        .ok()
        .and_then(|_| control::read_prefs_from_path(&lease_file_path))
        .is_some_and(|p| p.manual_hold && p.lease_owner_pid == std::process::id());
    let _ = std::fs::remove_file(&lease_file_path);
    let hook_liveness = crate::takeover::hook_liveness_report();
    let hook_observed = hook_liveness["hook_events_total"]
        .as_u64()
        .is_some_and(|n| n > 0);

    let lease_write_retries = lease_write.as_ref().ok().copied();
    let lease_write_error = lease_write.as_ref().err().cloned();

    let ok = manual_hold_observed
        && state_restored
        && send_error.is_none()
        && lease_roundtrip
        && hook_observed;

    json!({
        "ok": ok,
        "action": "self_test",
        "supported": true,
        "combo_sent": "Ctrl+Alt+M",
        "method": "SendInput chord with one-time self-test cookie -> real WH_KEYBOARD_LL hook -> pump -> state machine",
        "owner_before": owner_before.as_str(),
        "manual_hold_after_press": manual_hold_observed,
        "owner_after_press": owner_after_press.as_str(),
        "owner_after_restore": restored_owner.as_str(),
        "state_restored": state_restored,
        "elapsed_ms": start.elapsed().as_millis(),
        "send_error": send_error,
        "hooks_healthy": hooks_ok,
        "hardening_checks": {
            "lease_file_roundtrip": lease_roundtrip,
            "lease_file_write_retries": lease_write_retries,
            "lease_file_write_error": lease_write_error,
            "our_hook_observed_events": hook_observed,
        },
        "hook_liveness": hook_liveness,
        "lease_health": lease_health_report(),
        "hotkey_health": crate::takeover::control_switch_hotkey_report(hooks_ok),
    })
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
    // `enabled` controls physical-input takeover hooks/hotkeys; `visible` controls the
    // legacy bar. InputOnly hides the bar but keeps hooks active for human takeover.
    let bar_visible = mount.starts_active();
    let enabled = Arc::new(AtomicBool::new(true));
    let visible = Arc::new(AtomicBool::new(bar_visible));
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
        {
            let _g = lock_lease_local();
            self.state.reset_running();
            // A new task must never override an explicit shared human manual lock.
            sync_global_from_prefs_locked();
        }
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
        persist_global_lease();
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
    fn process_identity_recognizes_self_and_rejects_absent_pids() {
        let me = std::process::id();
        let started = crate::control::process_started_ms();
        assert!(started > 0, "creation time must be a real epoch timestamp");
        assert!(
            process_matches_owner(me, started),
            "our own pid+start time must read as alive"
        );
        assert!(
            process_matches_owner(me, 0),
            "legacy leases without a start time fall back to a plain liveness probe"
        );
        assert!(!process_matches_owner(0, 0), "pid 0 is never a lease owner");
        // 0x7FFF_FF00 is above the Windows pid ceiling and never used on Linux.
        assert!(
            !process_matches_owner(0x7FFF_FF00, started),
            "an absent pid must not be reported as a live owner"
        );
    }

    #[test]
    fn process_started_ms_is_cached_and_not_in_the_future() {
        let a = crate::control::process_started_ms();
        let b = crate::control::process_started_ms();
        assert_eq!(a, b, "creation time must be resolved once");
        // process_started_ms is epoch ms (matches FILETIME / lease_owner_started_ms),
        // NOT takeover::now_ms() which is GetTickCount64 on Windows.
        let epoch_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        assert!(a > 1_600_000_000_000, "expected epoch ms, got {a}");
        assert!(
            a <= epoch_now + 5_000,
            "creation time {a} after epoch now {epoch_now}"
        );
    }

    #[test]
    fn control_lease_blocks_agent_when_human_and_keeps_manual_hold_escape_in_unrestricted() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-supervise-prefs-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        global_state().reset_running();

        assert!(check_agent_control().is_ok());
        assert_eq!(set_owner(ControlOwner::Human), ControlOwner::Human);
        assert!(is_manual_hold());
        let err = check_agent_control().unwrap_err().to_string();
        assert!(err.contains("control_held_by_human"), "{err}");

        // Unrestricted policy relaxes only automatic (non-manual-hold) pauses: an explicit
        // human manual_hold and an explicit human STOP must still gate AI input so the human
        // escape hatch can never be bypassed by policy.
        control::update_prefs(|p| p.policy = ControlPolicy::Unrestricted, true);
        assert!(is_manual_hold());
        assert!(
            check_agent_control().is_err(),
            "Unrestricted must NOT bypass explicit manual_hold"
        );
        assert!(
            is_agent_interrupted(),
            "in-flight motion must abort on explicit human hold even in Unrestricted"
        );

        // Non-manual-hold automatic PAUSED is relaxed under Unrestricted, but STOP is not.
        control::update_prefs(
            |p| {
                p.manual_hold = false;
                p.control_paused = true;
                p.control_stopped = false;
            },
            true,
        );
        assert!(check_agent_control().is_ok());
        assert!(!is_agent_interrupted());
        control::update_prefs(
            |p| {
                p.control_stopped = true;
            },
            true,
        );
        assert!(check_agent_control().is_err());
        assert!(is_agent_interrupted());

        // Switching back to ManualSwitch re-enforces gate on ordinary pause until Agent reacquires.
        control::update_prefs(
            |p| {
                p.policy = ControlPolicy::ManualSwitch;
                p.control_stopped = false;
            },
            true,
        );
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

    #[test]
    fn cross_process_manual_lease_shared_via_prefs_file() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-shared-lease-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        global_state().reset_running();
        set_owner(ControlOwner::Agent);

        // Process A (local global_state) hands control to human.
        assert_eq!(set_owner(ControlOwner::Human), ControlOwner::Human);

        // Simulate a fresh independent process with clean in-memory state (status=RUNNING)
        // but the SAME shared prefs file on disk.
        global_state().reset_running();
        assert_eq!(
            global_state().owner(),
            ControlOwner::Agent,
            "fresh RAM alone looks RUNNING"
        );
        assert!(
            is_manual_hold(),
            "is_manual_hold must sync from shared prefs file"
        );
        assert_eq!(global_state().owner(), ControlOwner::Human);
        let err = check_agent_control().unwrap_err().to_string();
        assert!(err.contains("control_held_by_human"), "{err}");

        // Explicit set_owner(Agent) in any process releases the shared lock for all.
        assert_eq!(set_owner(ControlOwner::Agent), ControlOwner::Agent);
        set_owner(ControlOwner::Agent);
        global_state().reset_running();
        assert!(!is_manual_hold(), "release propagated via shared prefs");
        assert!(check_agent_control().is_ok());

        set_owner(ControlOwner::Agent);
        global_state().reset_running();
        control::reset_for_tests();
        // Keep CUA_HUB_PREFS_PATH pointed at a throwaway file (never user's real prefs).
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn operator_hold_engages_only_from_physical_hotkey_and_clears_on_handback() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-operator-hold-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        global_state().reset_running();
        set_owner(ControlOwner::Agent);
        assert!(!is_operator_hold());

        // 1) Programmatic release (what MCP `release` calls) does NOT set operator_hold.
        set_owner(ControlOwner::Human);
        assert!(is_manual_hold());
        assert!(!is_operator_hold());
        set_owner(ControlOwner::Agent);
        assert!(!is_manual_hold());

        // 2) Physical hotkey switch to Human sets manual_hold AND operator_hold on disk.
        assert_eq!(handle_control_switch_hotkey(), ControlOwner::Human);
        assert!(is_manual_hold());
        assert!(is_operator_hold());

        // Simulate a fresh process RAM state -> syncs from shared prefs file.
        global_state().reset_running();
        assert!(
            is_operator_hold(),
            "operator_hold must survive cross-process prefs sync"
        );
        assert!(is_manual_hold());
        let err = check_agent_control().unwrap_err().to_string();
        assert!(err.contains("control_held_by_human"), "{err}");
        assert!(err.contains("operator_hold=true"), "{err}");
        assert!(err.contains("forbidden"), "{err}");

        // 3) Human hands back via bar / tray (internal set_owner(Agent)): clears operator_hold.
        set_owner(ControlOwner::Agent);
        assert_eq!(current_owner(), ControlOwner::Agent);
        assert!(!is_operator_hold());
        assert!(!is_manual_hold());
        assert!(check_agent_control().is_ok());

        // Clean up while still pointed at isolated temp prefs.
        set_owner(ControlOwner::Agent);
        global_state().reset_running();
        control::reset_for_tests();
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn control_switch_hotkey_dedupes_multi_delivery_and_survives_stop() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-hotkey-dedupe-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        global_state().reset_running();
        control::update_prefs(|p| p.policy = ControlPolicy::ManualSwitch, true);

        // Simulate human typing Ctrl first (must not break hotkey if filtered; even if another
        // window's unpatched note_human_input paused us, dedupe handles physical chord properly).
        set_owner(ControlOwner::Agent);
        assert_eq!(handle_control_switch_hotkey(), ControlOwner::Human);
        assert!(is_manual_hold());

        // Same physical press delivered again via WM_HOTKEY / second process within 350ms:
        // must NOT toggle back to Agent.
        assert_eq!(handle_control_switch_hotkey(), ControlOwner::Human);
        assert_eq!(handle_control_switch_hotkey(), ControlOwner::Human);

        std::thread::sleep(std::time::Duration::from_millis(380));
        assert_eq!(handle_control_switch_hotkey(), ControlOwner::Agent);
        assert!(!is_manual_hold());
        assert!(check_agent_control().is_ok());

        // Ctrl+Alt+X stop locks AI globally; explicit hand-back to Agent clears STOPPED.
        handle_stop_hotkey();
        assert!(check_agent_control().is_err());
        assert_eq!(current_owner(), ControlOwner::Human);
        assert_eq!(set_owner(ControlOwner::Agent), ControlOwner::Agent);
        assert!(check_agent_control().is_ok());

        global_state().reset_running();
        control::reset_for_tests();
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn bar_toggle_is_idempotent_under_repeated_delivery_and_mouse_move_locks_when_idle() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "cua-hub-test-bar-toggle-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        global_state().reset_running();
        global_state().set_handback_grace(0);
        global_state().reset_mouse_anchor();
        control::update_prefs(|p| p.policy = ControlPolicy::ManualSwitch, true);
        set_owner(ControlOwner::Agent);
        global_state().set_handback_grace(0);

        // From Agent -> one bar click toggles to Human and locks AI cross-process via prefs file.
        assert_eq!(toggle_control_owner(), ControlOwner::Human);
        assert!(is_manual_hold());
        assert!(check_agent_control().is_err());

        // Second bar click (explicit human click later) -> returns cleanly to Agent and clears hold.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(toggle_control_owner(), ControlOwner::Agent);
        assert!(!is_manual_hold());
        assert!(check_agent_control().is_ok());
        assert!(control::read_prefs_fresh().handback_until_ms > 0);

        // Mouse move on desktop while AI idle (after grace window passed) locks human again.
        control::update_prefs(|p| p.handback_until_ms = 0, true);
        global_state().set_handback_grace(0);
        global_state().reset_mouse_anchor();
        let t0 = crate::takeover::now_ms();
        note_human_physical_mouse_move(500, 500, t0);
        note_human_physical_mouse_move(520, 520, t0 + 10);
        assert!(
            is_manual_hold(),
            "physical mouse move under manual policy locks idle AI"
        );
        assert!(check_agent_control().is_err());

        // After clean handback, mouse move within grace window does NOT re-lock.
        set_owner(ControlOwner::Agent);
        assert!(!is_manual_hold());
        let now = crate::takeover::now_ms();
        note_human_physical_mouse_move(600, 600, now);
        note_human_physical_mouse_move(650, 650, now + 10);
        assert!(
            !is_manual_hold(),
            "mouse movement during handback grace must not re-lock human"
        );

        global_state().reset_running();
        global_state().set_handback_grace(0);
        control::reset_for_tests();
        let _ = std::fs::remove_file(&tmp);
    }
}
