//! Human-takeover machinery for supervision mode.
//!
//! While the agent drives the desktop it owns the keyboard and mouse. This
//! module lets a human operator seize control at any moment — without a
//! manual switch they have to remember to flip:
//!
//! 1. **Automatic seizure**: a pair of low-level hooks (`WH_KEYBOARD_LL` /
//!    `WH_MOUSE_LL`) inspects every input event. cua-hub injects its own
//!    input through `SendInput`, which the OS tags with `LLKHF_INJECTED`;
//!    genuine physical input never carries that tag. The first real keystroke
//!    or mouse click flips the shared state to `PAUSED`, and the runner
//!    blocks before its next step. The hooks only act while supervision is
//!    enabled (`crate::supervise::supervision_enabled`) — turning supervision
//!    off makes them inert.
//! 2. **Manual hotkeys (explicit override)**: `Ctrl+Alt+H` toggles pause /
//!    resume, `Ctrl+Alt+X` stops the task outright, `Ctrl+Alt+O` toggles the
//!    whole supervision mode (bar + hooks) as the fallback when the control
//!    bar itself is hidden or turned off.
//! 3. **Idle auto-resume**: once the human stops touching the machine for
//!    `IDLE_AUTO_RESUME_MS`, the agent picks back up on its own.
//!
//! The hook callbacks do almost no work — read a flag, bump a timestamp,
//! touch one atomic — because Windows silently unhooks a low-level hook whose
//! callback blocks longer than `LowLevelHooksTimeout`. The callbacks never
//! swallow input (always `CallNextHookEx`), and Windows removes a dead
//! process's hooks by itself — the process cannot lock the keyboard/mouse.
//!
//! Non-Windows platforms get a no-op implementation with the same API.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, Ordering};
#[cfg(any(windows, test))]
use std::sync::Arc;

use crate::control::{ControlOwner, ControlPolicy};

/// Shared takeover state machine.
///
/// `status` is read by the runner (to gate each step), by `input::apply` (to
/// prevent mouse/keyboard fights) and by the overlay (to recolor the bar); it
/// is written by the hook callbacks (auto seizure), the hotkey/bar switch
/// (`hand_to_human`/`hand_to_agent`) and the auto-resume tick.
#[derive(Debug)]
pub struct TakeoverState {
    status: AtomicU8,
    /// Explicit human lock: stays `PAUSED` even after idle until handed back
    /// to Agent (`Ctrl+Alt+M`, `[人工控]`/`[AI 控]`, or `pointer_control`).
    manual_hold: AtomicBool,
    /// `GetTickCount64()` of the last genuine human input, in ms.
    last_human: AtomicU64,
    /// Milliseconds without human input after which the agent auto-resumes.
    #[cfg_attr(not(windows), allow(dead_code))]
    idle_auto_resume_ms: AtomicU64,
    /// `false` if low-level hook installation failed or the hook pump exited
    /// unexpectedly while supervision was active.
    hooks_healthy: AtomicBool,
    /// Monotonically incremented whenever physical preemption (mouse move > 12px,
    /// double-Esc, or human input) revokes in-flight action queues.
    abort_epoch: AtomicU64,
    /// `true` while an agent flow/chain is actively executing steps.
    agent_busy: AtomicBool,
    /// Starting mouse anchor for detecting >12px physical mouse preemption.
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    anchor_valid: AtomicBool,
    /// Timestamp (ms) of the last physical `VK_ESCAPE` keydown for double-Esc e-stop.
    last_esc_ms: AtomicU64,
}

pub const RUNNING: u8 = 0;
pub const PAUSED: u8 = 1;
pub const STOPPED: u8 = 2;

/// How long the human must leave the machine alone before the agent resumes.
const IDLE_AUTO_RESUME_MS: u64 = 2500;
/// Manhattan distance threshold (px) for physical mouse preemption while busy.
pub const MOUSE_PREEMPT_THRESHOLD_PX: i32 = 12;
/// Window (ms) within which two physical `Esc` presses trigger emergency stop.
pub const DOUBLE_ESC_WINDOW_MS: u64 = 1000;

impl Default for TakeoverState {
    fn default() -> Self {
        Self::new()
    }
}

impl TakeoverState {
    pub fn new() -> Self {
        Self {
            status: AtomicU8::new(RUNNING),
            manual_hold: AtomicBool::new(false),
            last_human: AtomicU64::new(0),
            idle_auto_resume_ms: AtomicU64::new(IDLE_AUTO_RESUME_MS),
            hooks_healthy: AtomicBool::new(true),
            abort_epoch: AtomicU64::new(0),
            agent_busy: AtomicBool::new(false),
            anchor_x: AtomicI32::new(0),
            anchor_y: AtomicI32::new(0),
            anchor_valid: AtomicBool::new(false),
            last_esc_ms: AtomicU64::new(0),
        }
    }

    /// Force-resets to `RUNNING` for a fresh supervised task.
    pub fn reset_running(&self) {
        self.manual_hold.store(false, Ordering::Relaxed);
        self.status.store(RUNNING, Ordering::Relaxed);
    }

    /// Resumes a paused agent (`PAUSED -> RUNNING`); a `STOPPED` task is never
    /// revived here — only a fresh `begin_task` may reset it.
    pub fn resume_running(&self) {
        self.manual_hold.store(false, Ordering::Relaxed);
        let _ = self
            .status
            .compare_exchange(PAUSED, RUNNING, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Current status: [`RUNNING`], [`PAUSED`] or [`STOPPED`].
    pub fn status(&self) -> u8 {
        self.status.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.status() == PAUSED
    }

    pub fn is_stopped(&self) -> bool {
        self.status() == STOPPED
    }

    pub fn is_manual_hold(&self) -> bool {
        self.manual_hold.load(Ordering::Relaxed)
    }

    pub fn owner(&self) -> ControlOwner {
        if self.status() == RUNNING {
            ControlOwner::Agent
        } else {
            ControlOwner::Human
        }
    }

    pub fn set_idle_auto_resume_ms(&self, ms: u64) {
        self.idle_auto_resume_ms
            .store(ms.clamp(200, 60_000), Ordering::Relaxed);
    }

    /// Explicitly hand desktop control to the human operator and lock the AI out
    /// until `hand_to_agent()` (or `reset_running()`) is triggered.
    pub fn hand_to_human(&self) {
        self.last_human.store(now_ms(), Ordering::Relaxed);
        self.manual_hold.store(true, Ordering::Relaxed);
        let _ = self
            .status
            .compare_exchange(RUNNING, PAUSED, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Explicitly hand desktop control back to the AI agent (clears `manual_hold`).
    pub fn hand_to_agent(&self) {
        self.manual_hold.store(false, Ordering::Relaxed);
        self.last_human.store(now_ms(), Ordering::Relaxed);
        let _ = self
            .status
            .compare_exchange(PAUSED, RUNNING, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Toggle control lease between AI and Human, returning the new owner.
    pub fn toggle_control_owner(&self) -> ControlOwner {
        match self.status() {
            RUNNING => {
                self.hand_to_human();
                ControlOwner::Human
            }
            PAUSED => {
                self.hand_to_agent();
                ControlOwner::Agent
            }
            _ => ControlOwner::Human,
        }
    }

    /// Marks that genuine human input just arrived. Only flips `RUNNING` to
    /// `PAUSED`; a manual `STOPPED` is never silently undone by input.
    /// Under [`ControlPolicy::ManualSwitch`], also engages `manual_hold` so
    /// the AI never auto-steals focus back on idle.
    pub fn note_human_input(&self, now_ms: u64) {
        self.last_human.store(now_ms, Ordering::Relaxed);
        self.abort_epoch.fetch_add(1, Ordering::Relaxed);
        if crate::control::current_policy() == ControlPolicy::ManualSwitch {
            self.manual_hold.store(true, Ordering::Relaxed);
        }
        let _ = self
            .status
            .compare_exchange(RUNNING, PAUSED, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn abort_epoch(&self) -> u64 {
        self.abort_epoch.load(Ordering::Relaxed)
    }

    pub fn bump_abort_epoch(&self) -> u64 {
        self.abort_epoch.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn is_agent_busy(&self) -> bool {
        self.agent_busy.load(Ordering::Relaxed)
    }

    pub fn set_agent_busy(&self, busy: bool) {
        self.agent_busy.store(busy, Ordering::Relaxed);
        self.anchor_valid.store(false, Ordering::Relaxed);
    }

    /// Handle a non-injected physical `WM_MOUSEMOVE` at `(x, y)` in O(1) atomic ops.
    /// When the agent is actively executing (`is_agent_busy()`), establishes an
    /// anchor on the first event and immediately preempts (`note_human_input` +
    /// `abort_epoch++`) once Manhattan movement exceeds [`MOUSE_PREEMPT_THRESHOLD_PX`].
    pub fn note_physical_mouse_move(&self, x: i32, y: i32, now_ms: u64) -> bool {
        if !self.is_agent_busy() {
            return false;
        }
        if !self.anchor_valid.swap(true, Ordering::Relaxed) {
            self.anchor_x.store(x, Ordering::Relaxed);
            self.anchor_y.store(y, Ordering::Relaxed);
            return false;
        }
        let ax = self.anchor_x.load(Ordering::Relaxed);
        let ay = self.anchor_y.load(Ordering::Relaxed);
        let dist = x
            .saturating_sub(ax)
            .abs()
            .saturating_add(y.saturating_sub(ay).abs());
        if dist > MOUSE_PREEMPT_THRESHOLD_PX {
            self.anchor_x.store(x, Ordering::Relaxed);
            self.anchor_y.store(y, Ordering::Relaxed);
            self.note_human_input(now_ms);
            return true;
        }
        false
    }

    /// Handle a non-injected physical `VK_ESCAPE` keydown. Two presses within
    /// [`DOUBLE_ESC_WINDOW_MS`] (1 second) trigger an immediate emergency lock
    /// to human control and increment `abort_epoch`.
    pub fn note_physical_escape(&self, now_ms: u64) -> bool {
        let prev = self.last_esc_ms.swap(now_ms, Ordering::Relaxed);
        if prev != 0 && now_ms.saturating_sub(prev) <= DOUBLE_ESC_WINDOW_MS {
            self.last_esc_ms.store(0, Ordering::Relaxed);
            self.abort_epoch.fetch_add(1, Ordering::Relaxed);
            self.hand_to_human();
            return true;
        }
        false
    }

    /// Manual pause toggle from hotkey (`Ctrl+Alt+H`).
    pub fn toggle_pause(&self) {
        match self.status() {
            RUNNING => self.hand_to_human(),
            PAUSED => self.hand_to_agent(),
            _ => {}
        }
    }

    pub fn stop(&self) {
        self.status.store(STOPPED, Ordering::Relaxed);
    }

    /// Returns `false` if low-level hook installation failed or the hook loop
    /// exited abnormally while supervision was active.
    pub fn hooks_healthy(&self) -> bool {
        self.hooks_healthy.load(Ordering::Relaxed)
    }

    /// Marks the low-level hooks as degraded and hands control to the human
    /// operator so the agent cannot run unsupervised without a live kill-switch.
    pub fn mark_hooks_degraded(&self) {
        self.hooks_healthy.store(false, Ordering::Relaxed);
        if !self.is_stopped() {
            self.hand_to_human();
        }
    }

    /// Resumes when the human has been idle past the threshold (only under
    /// [`ControlPolicy::AutoYield`] when `manual_hold` is not engaged).
    pub fn auto_resume_if_idle(&self) -> bool {
        if self.status() != PAUSED
            || self.manual_hold.load(Ordering::Relaxed)
            || crate::recorder::is_recording()
            || crate::control::current_policy() != ControlPolicy::AutoYield
        {
            return false;
        }
        let last = self.last_human.load(Ordering::Relaxed);
        let idle_ms = self.idle_auto_resume_ms.load(Ordering::Relaxed);
        if last != 0 && now_ms().saturating_sub(last) >= idle_ms {
            self.status.store(RUNNING, Ordering::Relaxed);
            return true;
        }
        false
    }
}

/// Fail-safe RAII guard for the low-level hook message loop.
///
/// If the hook thread panics or exits unexpectedly while supervision is active
/// and the task is not already `STOPPED`, this guard automatically hands
/// control back to the human (`hand_to_human()`) and marks hooks degraded.
#[cfg(any(windows, test))]
struct HookLoopGuard {
    state: Arc<TakeoverState>,
    supervision_active: fn() -> bool,
}

#[cfg(any(windows, test))]
impl HookLoopGuard {
    #[cfg(windows)]
    fn new(state: Arc<TakeoverState>) -> Self {
        Self {
            state,
            supervision_active: crate::supervise::supervision_enabled,
        }
    }

    #[cfg(test)]
    fn with_supervision_check(state: Arc<TakeoverState>, supervision_active: fn() -> bool) -> Self {
        Self {
            state,
            supervision_active,
        }
    }
}

#[cfg(any(windows, test))]
impl Drop for HookLoopGuard {
    fn drop(&mut self) {
        if !self.state.is_stopped() && (self.supervision_active)() {
            self.state.mark_hooks_degraded();
        }
    }
}

/// Win32 `MSLLHOOKSTRUCT.flags` bit for programmatic `SendInput` mouse events (`LLMHF_INJECTED`).
/// Distinct from `LLKHF_INJECTED` (`0x10`, bit 4), which applies only to `KBDLLHOOKSTRUCT`.
#[cfg(any(windows, test))]
const LLMHF_INJECTED: u32 = 0x0000_0001;
/// Win32 `MSLLHOOKSTRUCT.flags` bit for lower-IL injected mouse events (`LLMHF_LOWER_IL_INJECTED`).
#[cfg(any(windows, test))]
const LLMHF_LOWER_IL_INJECTED: u32 = 0x0000_0002;

#[cfg(any(windows, test))]
pub(crate) fn is_injected_mouse_event(flags: u32) -> bool {
    flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0
}

#[cfg(windows)]
pub use imp::spawn_takeover_shared;

#[cfg(windows)]
mod imp {
    use super::{is_injected_mouse_event, now_ms, HookLoopGuard, TakeoverState};
    use std::sync::Arc;
    use std::time::Duration;

    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyState, RegisterHotKey, SendInput, INPUT, INPUT_KEYBOARD,
        KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VIRTUAL_KEY, VK_CAPITAL,
        VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW,
        SetWindowsHookExW, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, MSLLHOOKSTRUCT,
        MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_HOTKEY,
        WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
        WM_SYSKEYDOWN,
    };

    /// Low-level hook timeout is 300ms by default; stay far under it by doing
    /// nothing but an atomic write and a timestamp in the callbacks below.
    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let msg = wparam.0 as u32;
        if code >= 0 && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            // cua-hub's own SendInput events carry LLKHF_INJECTED; physical
            // keystrokes never do. Only the latter mean "a human is typing".
            // `flags`/`LLKHF_INJECTED` are `KBDLLHOOKSTRUCT_FLAGS` newtypes
            // over u32, so compare the raw bits.
            if kb.flags.0 & LLKHF_INJECTED.0 == 0 {
                let ts = now_ms();
                if crate::supervise::supervision_enabled() {
                    if let Some(st) = super::shared_state() {
                        if kb.vkCode == VK_ESCAPE.0 as u32 {
                            st.note_physical_escape(ts);
                        }
                        st.note_human_input(ts);
                    }
                }
                if crate::recorder::is_recording() {
                    let down =
                        |vk: VIRTUAL_KEY| (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0;
                    let modifiers = crate::recorder::Modifiers {
                        ctrl: down(VK_CONTROL),
                        alt: down(VK_MENU),
                        shift: down(VK_SHIFT),
                        win: down(VK_LWIN) || down(VK_RWIN),
                        caps_lock: (GetKeyState(VK_CAPITAL.0 as i32) as u16) & 0x0001 != 0,
                    };
                    crate::recorder::push_hook_event(crate::recorder::RawInputEvent::KeyDown {
                        vk: kb.vkCode as u16,
                        modifiers,
                        ts_ms: ts,
                    });
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let msg = wparam.0 as u32;
        if code >= 0 && msg == WM_MOUSEMOVE {
            let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            if !is_injected_mouse_event(ms.flags) && crate::supervise::supervision_enabled() {
                if let Some(st) = super::shared_state() {
                    st.note_physical_mouse_move(ms.pt.x, ms.pt.y, now_ms());
                }
            }
            return CallNextHookEx(None, code, wparam, lparam);
        }
        if code >= 0
            && (msg == WM_LBUTTONDOWN
                || msg == WM_RBUTTONDOWN
                || msg == WM_MBUTTONDOWN
                || msg == WM_MOUSEWHEEL)
        {
            let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            // MSLLHOOKSTRUCT.flags uses LLMHF_INJECTED (0x01) / LLMHF_LOWER_IL_INJECTED (0x02),
            // NOT LLKHF_INJECTED (0x10).
            if !is_injected_mouse_event(ms.flags) {
                let ts = now_ms();
                if crate::supervise::supervision_enabled() {
                    if let Some(st) = super::shared_state() {
                        st.note_human_input(ts);
                    }
                }
                if crate::recorder::is_recording() {
                    let ev = match msg {
                        WM_LBUTTONDOWN => Some(crate::recorder::RawInputEvent::MouseClick {
                            x: ms.pt.x,
                            y: ms.pt.y,
                            button: cua_core::MouseButton::Left,
                            ts_ms: ts,
                        }),
                        WM_RBUTTONDOWN => Some(crate::recorder::RawInputEvent::MouseClick {
                            x: ms.pt.x,
                            y: ms.pt.y,
                            button: cua_core::MouseButton::Right,
                            ts_ms: ts,
                        }),
                        WM_MBUTTONDOWN => Some(crate::recorder::RawInputEvent::MouseClick {
                            x: ms.pt.x,
                            y: ms.pt.y,
                            button: cua_core::MouseButton::Middle,
                            ts_ms: ts,
                        }),
                        WM_MOUSEWHEEL => {
                            let delta = ((ms.mouseData >> 16) & 0xFFFF) as u16 as i16 as i32;
                            Some(crate::recorder::RawInputEvent::MouseWheel {
                                x: ms.pt.x,
                                y: ms.pt.y,
                                delta_y: delta,
                                ts_ms: ts,
                            })
                        }
                        _ => None,
                    };
                    if let Some(raw) = ev {
                        crate::recorder::push_hook_event(raw);
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    const HK_TOGGLE: i32 = 1;
    const HK_STOP: i32 = 2;
    const HK_BAR: i32 = 3;
    const HK_CONTROL_SWITCH: i32 = 4;
    const HK_TEACH_TOGGLE: i32 = 5;
    const HK_RECORD_TOGGLE: i32 = 6;

    /// Drives the hook + hotkey message loop for the process lifetime. The
    /// hooks and hotkeys die with the process — the supervision hub that owns
    /// them is process-wide, so there is no per-run unhook path.
    fn run_takeover_loop(state: Arc<TakeoverState>) {
        // Shared state is published through a process-global so the hook
        // callbacks (which only receive a code/wparam/lparam) can reach it.
        super::publish_state(state.clone());
        // Fail-safe guard: if this loop ever exits unexpectedly while
        // supervision is active, hand control back to the human immediately.
        let _loop_guard = HookLoopGuard::new(state.clone());

        unsafe {
            let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0);
            let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
            if let Err(ref err) = kb_hook {
                tracing::error!(
                    error = %err,
                    "failed to install WH_KEYBOARD_LL takeover hook; marking hooks degraded"
                );
                state.mark_hooks_degraded();
            }
            if let Err(ref err) = mouse_hook {
                tracing::error!(
                    error = %err,
                    "failed to install WH_MOUSE_LL takeover hook; marking hooks degraded"
                );
                state.mark_hooks_degraded();
            }
            let _keep_hooks = (kb_hook, mouse_hook);

            // Manual overrides:
            // - Ctrl+Alt+M toggles Human/AI control lease
            // - Ctrl+Alt+T toggles smooth teach-mode pointer + halo
            // - Ctrl+Alt+H toggles pause/resume
            // - Ctrl+Alt+X stops the task outright
            // - Ctrl+Alt+O toggles supervision bar visibility
            let _ = RegisterHotKey(
                None,
                HK_TOGGLE,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from('H' as u16),
            );
            let _ = RegisterHotKey(
                None,
                HK_STOP,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from('X' as u16),
            );
            let _ = RegisterHotKey(
                None,
                HK_BAR,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from('O' as u16),
            );
            let _ = RegisterHotKey(
                None,
                HK_CONTROL_SWITCH,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from('M' as u16),
            );
            let _ = RegisterHotKey(
                None,
                HK_TEACH_TOGGLE,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from('T' as u16),
            );
            let _ = RegisterHotKey(
                None,
                HK_RECORD_TOGGLE,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from('R' as u16),
            );

            let mut msg = MSG::default();
            loop {
                // Drain all queued messages (hotkeys + low-level hook callbacks).
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_HOTKEY {
                        match msg.wParam.0 as i32 {
                            HK_TOGGLE => {
                                state.toggle_pause();
                                if state.owner() == crate::control::ControlOwner::Agent {
                                    nudge_modifier_release();
                                } else {
                                    crate::supervise::hide_cursor_overlay();
                                }
                            }
                            HK_STOP => {
                                state.stop();
                                crate::supervise::hide_cursor_overlay();
                            }
                            HK_BAR => crate::supervise::toggle_supervision(),
                            HK_CONTROL_SWITCH => {
                                if crate::supervise::toggle_control_owner()
                                    == crate::control::ControlOwner::Agent
                                {
                                    nudge_modifier_release();
                                }
                            }
                            HK_TEACH_TOGGLE => {
                                let _ = crate::supervise::toggle_teach_mode();
                            }
                            HK_RECORD_TOGGLE => {
                                let _ = crate::supervise::toggle_recording();
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let _ = DispatchMessageW(&msg);
                }

                // Idle auto-resume: the human walked away, hand control back.
                if state.auto_resume_if_idle() {
                    // The human may still be physically holding Ctrl/Alt (e.g.
                    // they just pressed Ctrl+Alt+H before walking off); release
                    // the stray modifiers so the agent's next injected
                    // keystroke can't combine with them into a shortcut.
                    nudge_modifier_release();
                }

                // Event-driven wait: wakes immediately (<0.1ms) on any input
                // or queued message while still timing out every 40ms to check
                // idle auto-resume.
                let _ = MsgWaitForMultipleObjectsEx(None, 40, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }

    /// Best-effort synthesized Ctrl release.
    ///
    /// If the human pressed Ctrl+Alt+H, the physical Ctrl/Alt keys are still
    /// down when the agent resumes; without this nudge the next injected
    /// keystroke would combine with them into an unintended shortcut.
    pub fn nudge_modifier_release() {
        unsafe {
            // GetAsyncKeyState returns i16; the high bit is set while the key
            // is physically down. Widen to u16 before masking so 0x8000 fits.
            let down = |vk: VIRTUAL_KEY| (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0;
            if !(down(VK_CONTROL) || down(VK_MENU)) {
                return;
            }
            for vk in [VK_CONTROL, VK_MENU] {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk.0),
                            wScan: 0,
                            dwFlags: KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    /// Spawns the takeover thread bound to an existing shared state (the
    /// supervision hub owns the state machine; hooks just write into it).
    pub fn spawn_takeover_shared(state: Arc<TakeoverState>) {
        std::thread::Builder::new()
            .name("cua-takeover".into())
            .spawn(move || run_takeover_loop(state))
            .expect("spawn takeover thread");
        // Give the hook a moment to install so the very first human input is
        // already observed by the time run_task reaches its first step.
        std::thread::sleep(Duration::from_millis(60));
    }
}

#[cfg(windows)]
use std::sync::Mutex;

#[cfg(windows)]
static SHARED: Mutex<Option<Arc<TakeoverState>>> = Mutex::new(None);

#[cfg(windows)]
fn publish_state(state: Arc<TakeoverState>) {
    if let Ok(mut slot) = SHARED.lock() {
        *slot = Some(state);
    }
}

#[cfg(windows)]
fn shared_state() -> Option<Arc<TakeoverState>> {
    SHARED.lock().ok().and_then(|slot| slot.clone())
}

pub fn now_ms() -> u64 {
    #[cfg(windows)]
    unsafe {
        windows::Win32::System::SystemInformation::GetTickCount64()
    }
    #[cfg(not(windows))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_input_pauses_running_but_not_stopped() {
        let st = TakeoverState::new();
        assert_eq!(st.status(), RUNNING);
        st.note_human_input(1000);
        assert_eq!(st.status(), PAUSED);
        // A stopped task is never silently un-stopped by input.
        st.stop();
        st.note_human_input(2000);
        assert_eq!(st.status(), STOPPED);
    }

    #[test]
    fn idle_auto_resume_only_after_threshold() {
        let _guard = crate::control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::control::reset_for_tests();
        // Drive the threshold rather than the wall clock: a huge threshold can
        // never elapse during the test, so no resume is correct; a zero
        // threshold is always exceeded, so an immediate resume is correct.
        let st = TakeoverState::new();
        st.idle_auto_resume_ms.store(u64::MAX, Ordering::Relaxed);
        st.note_human_input(now_ms());
        assert_eq!(st.status(), PAUSED);
        assert!(!st.auto_resume_if_idle(), "huge threshold must not resume");
        assert_eq!(st.status(), PAUSED);

        // A zero threshold is always past due, so the agent resumes at once.
        st.idle_auto_resume_ms.store(0, Ordering::Relaxed);
        assert!(st.auto_resume_if_idle());
        assert_eq!(st.status(), RUNNING);
        // Already running: a further idle check is a no-op.
        assert!(!st.auto_resume_if_idle());
    }

    #[test]
    fn manual_hold_and_manual_policy_prevent_auto_resume() {
        let _guard = crate::control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::control::reset_for_tests();

        let st = TakeoverState::new();
        st.idle_auto_resume_ms.store(0, Ordering::Relaxed);
        st.hand_to_human();
        assert_eq!(st.owner(), ControlOwner::Human);
        assert!(st.is_manual_hold());
        assert!(
            !st.auto_resume_if_idle(),
            "explicit manual hold must never auto-resume"
        );

        assert_eq!(st.toggle_control_owner(), ControlOwner::Agent);
        assert_eq!(st.owner(), ControlOwner::Agent);
        assert!(!st.is_manual_hold());

        // Under ManualSwitch policy, physical input also locks manual_hold.
        let tmp = std::env::temp_dir().join("cua-hub-test-takeover-prefs.json");
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        crate::control::update_prefs(|p| p.policy = ControlPolicy::ManualSwitch, false);
        st.note_human_input(now_ms());
        assert!(st.is_manual_hold());
        assert!(!st.auto_resume_if_idle());

        st.hand_to_agent();
        assert_eq!(st.owner(), ControlOwner::Agent);
        crate::control::reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn toggle_pause_round_trips() {
        let st = TakeoverState::new();
        st.toggle_pause();
        assert_eq!(st.status(), PAUSED);
        st.toggle_pause();
        assert_eq!(st.status(), RUNNING);
        // Stop is one-way even for the toggle.
        st.stop();
        st.toggle_pause();
        assert_eq!(st.status(), STOPPED);
    }

    #[test]
    fn stop_then_input_stays_stopped() {
        let st = TakeoverState::new();
        st.stop();
        st.note_human_input(1);
        assert_eq!(st.status(), STOPPED);
        assert!(st.is_stopped());
    }

    #[test]
    fn reset_and_resume_semantics() {
        let st = TakeoverState::new();
        st.note_human_input(1);
        assert_eq!(st.status(), PAUSED);
        // A fresh supervised task resets everything back to RUNNING.
        st.reset_running();
        assert_eq!(st.status(), RUNNING);

        // resume_running lifts a pause (the ⏻ off path) …
        st.note_human_input(2);
        assert_eq!(st.status(), PAUSED);
        st.resume_running();
        assert_eq!(st.status(), RUNNING);

        // … but never revives a stopped task — only reset_running may.
        st.stop();
        st.resume_running();
        assert_eq!(st.status(), STOPPED);
        st.reset_running();
        assert_eq!(st.status(), RUNNING);
    }

    #[test]
    fn injected_mouse_flags_match_llmhf_not_llkhf() {
        assert!(!is_injected_mouse_event(0));
        assert!(is_injected_mouse_event(0x01)); // LLMHF_INJECTED
        assert!(is_injected_mouse_event(0x02)); // LLMHF_LOWER_IL_INJECTED
        assert!(!is_injected_mouse_event(0x10)); // LLKHF_INJECTED is keyboard-only
    }

    #[test]
    fn hook_loop_guard_locks_agent_to_human_on_abnormal_exit() {
        let st = Arc::new(TakeoverState::new());
        assert!(st.hooks_healthy());
        assert_eq!(st.owner(), ControlOwner::Agent);

        {
            let _guard = HookLoopGuard::with_supervision_check(st.clone(), || true);
            // Simulate hook thread unwinding / exiting unexpectedly while running.
        }

        assert!(!st.hooks_healthy());
        assert_eq!(st.status(), PAUSED);
        assert!(st.is_manual_hold());
        assert_eq!(st.owner(), ControlOwner::Human);

        // When supervision is inactive, guard drop must not hijack a running task.
        let st_unsupervised = Arc::new(TakeoverState::new());
        {
            let _guard = HookLoopGuard::with_supervision_check(st_unsupervised.clone(), || false);
        }
        assert!(st_unsupervised.hooks_healthy());
        assert_eq!(st_unsupervised.status(), RUNNING);

        // A stopped task stays STOPPED even if the guard drops under supervision.
        let st_stopped = Arc::new(TakeoverState::new());
        st_stopped.stop();
        {
            let _guard = HookLoopGuard::with_supervision_check(st_stopped.clone(), || true);
        }
        assert_eq!(st_stopped.status(), STOPPED);
        assert!(st_stopped.hooks_healthy());
    }

    #[test]
    fn mark_hooks_degraded_hands_control_to_human_unless_stopped() {
        let st = TakeoverState::new();
        assert!(st.hooks_healthy());
        st.mark_hooks_degraded();
        assert!(!st.hooks_healthy());
        assert_eq!(st.status(), PAUSED);
        assert!(st.is_manual_hold());

        let stopped = TakeoverState::new();
        stopped.stop();
        stopped.mark_hooks_degraded();
        assert!(!stopped.hooks_healthy());
        assert_eq!(stopped.status(), STOPPED);
    }

    #[test]
    fn physical_mouse_move_over_12px_while_busy_bumps_abort_epoch_and_pauses() {
        let st = TakeoverState::new();
        assert_eq!(st.abort_epoch(), 0);
        // Idle agent ignores mouse movement.
        assert!(!st.note_physical_mouse_move(100, 100, 10));
        assert!(!st.note_physical_mouse_move(200, 200, 20));
        assert_eq!(st.abort_epoch(), 0);
        assert_eq!(st.status(), RUNNING);

        // Active agent establishes anchor and ignores micro-jitter <= 12px.
        st.set_agent_busy(true);
        assert!(!st.note_physical_mouse_move(100, 100, 30));
        assert!(!st.note_physical_mouse_move(106, 106, 40)); // Manhattan = 12 <= 12
        assert_eq!(st.abort_epoch(), 0);
        assert_eq!(st.status(), RUNNING);

        // Moving > 12px immediately preempts and increments abort_epoch.
        assert!(st.note_physical_mouse_move(110, 105, 50)); // Manhattan = 15 > 12
        assert_eq!(st.abort_epoch(), 1);
        assert_eq!(st.status(), PAUSED);
    }

    #[test]
    fn double_escape_within_one_second_locks_human_and_bumps_abort_epoch() {
        let st = TakeoverState::new();
        assert!(!st.note_physical_escape(1000));
        assert_eq!(st.abort_epoch(), 0);
        assert!(!st.is_manual_hold());

        // Second Esc outside 1s window does not trigger emergency stop.
        assert!(!st.note_physical_escape(2500));
        assert_eq!(st.abort_epoch(), 0);
        assert!(!st.is_manual_hold());

        // Second Esc within 1s window triggers immediate emergency lock + abort_epoch++.
        assert!(st.note_physical_escape(3100));
        assert_eq!(st.abort_epoch(), 1);
        assert!(st.is_manual_hold());
        assert_eq!(st.status(), PAUSED);
    }
}
