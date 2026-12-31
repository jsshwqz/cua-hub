//! Non-obstructive 4-edge click-through aurora border glow & Windows System Tray
//! visual-mode switch (`Shell_NotifyIconW` + `Ctrl+Alt+V`).
//!
//! Why 4 ultra-thin (`4px`) edge strips instead of a full-screen window or floating bar:
//! 1. **Zero workspace obstruction**: the interior 99.6% of the monitor has no window
//!    at all, and the 4 outer edge strips carry `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`
//!    so every mouse click and keystroke passes straight through.
//! 2. **Minimal DWM memory**: four `4px` layered strips allocate <1% of the bitmap
//!    surface of a full-screen `1920x1080` overlay.
//! 3. **Capture-immune**: `SetWindowDisplayAffinity(..., WDA_EXCLUDEFROMCAPTURE)` keeps
//!    the border out of all screenshots.
//! 4. **Zero-clutter manual switch**: a native Windows System Tray icon (plus global
//!    hotkey `Ctrl+Alt+V`) lets the user switch between `Ambient` (border + 2nd pointer),
//!    `CursorOnly`, `BorderOnly`, and `Off` with 0 pixels covering EPLAN/SMART windows.

pub const EDGE_THICKNESS: i32 = 4;

/// Semantic color state of the 4-edge aurora border.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AmbientPhase {
    /// AI is actively reading, clicking, typing, or transitioning between steps.
    Active,
    /// AI paused for HITL (`pause_for_human`) or human holds desktop control.
    WaitingHuman,
    /// Human demonstration recorder (`Ctrl+Alt+R`) is capturing steps.
    Recording,
}

/// Signature `cua-hub` BGR color for each ambient phase.
pub fn phase_bgr_color(phase: AmbientPhase) -> u32 {
    match phase {
        // Signature emerald-teal: RGB(0, 220, 150) -> BGR 0x0096DC00
        AmbientPhase::Active => 0x0096_DC00,
        // Warm amber: RGB(255, 176, 0) -> BGR 0x0000B0FF
        AmbientPhase::WaitingHuman => 0x0000_B0FF,
        // Coral ruby: RGB(255, 80, 88) -> BGR 0x005850FF
        AmbientPhase::Recording => 0x0058_50FF,
    }
}

/// Non-overlapping `(x, y, width, height)` rectangles for `[Top, Bottom, Left, Right]`
/// `thickness`-pixel edge strips around a `(screen_w x screen_h)` display.
pub fn compute_edge_strips(
    screen_w: i32,
    screen_h: i32,
    thickness: i32,
) -> [(i32, i32, i32, i32); 4] {
    let w = screen_w.max(32);
    let h = screen_h.max(32);
    let t = thickness.clamp(1, 16);
    let side_h = (h - 2 * t).max(1);
    [
        (0, 0, w, t),
        (0, h - t, w, t),
        (0, t, t, side_h),
        (w - t, t, t, side_h),
    ]
}

/// Smooth breathing opacity (`96..=208`) from a wrapping `0..=255` triangle phase counter.
pub fn breathing_alpha(phase_tick: u8) -> u8 {
    let wave = if phase_tick < 128 {
        phase_tick as u16 * 2
    } else {
        (255 - phase_tick) as u16 * 2
    };
    (96 + (wave * 112) / 256) as u8
}

static TRAY_UPDATE_NOTICE: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
    std::sync::OnceLock::new();

/// Set or clear a short update status badge shown in the Windows system tray tooltip.
pub fn set_tray_update_notice(note: Option<String>) {
    let cell = TRAY_UPDATE_NOTICE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = cell.lock() {
        *guard = note.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
    }
}

/// Read the current tray update status badge, if any.
pub fn tray_update_notice() -> Option<String> {
    let cell = TRAY_UPDATE_NOTICE.get_or_init(|| std::sync::Mutex::new(None));
    cell.lock().ok().and_then(|g| g.clone())
}

/// Format the concise tray tooltip (Windows `NOTIFYICONDATAW.szTip` holds up to 127 UTF-16 chars).
pub fn format_tray_tooltip(version: &str, mode_label: &str, update_notice: Option<&str>) -> String {
    match update_notice.map(str::trim).filter(|s| !s.is_empty()) {
        Some(note) => format!("cua-hub v{version} [{note}] | 视觉: {mode_label}"),
        None => format!("cua-hub v{version} 视觉: {mode_label} (左键切换/右键菜单/Ctrl+Alt+V)"),
    }
}

#[cfg(windows)]
pub use imp::WindowsAmbientHud;

#[cfg(windows)]
mod imp {
    use super::{
        breathing_alpha, compute_edge_strips, phase_bgr_color, AmbientPhase, EDGE_THICKNESS,
    };
    use crate::control::{self, VisualMode};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
        POINT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, HGDIOBJ,
        PAINTSTRUCT,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
        NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadIconW,
        PeekMessageW, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
        SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW,
        ShowWindow, TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
        IDI_APPLICATION, LWA_ALPHA, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
        PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CLOSE, WM_DESTROY,
        WM_HOTKEY, WM_LBUTTONUP, WM_PAINT, WM_QUIT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const WM_TRAYICON: u32 = WM_APP + 42;
    const TRAY_UID: u32 = 1;
    // Fixed identity so a dead process's orphaned icon can be deleted on next startup.
    const TRAY_ICON_GUID: GUID = GUID::from_u128(0x6c74678b8d424a91b7c3e5d20f1a9042u128);
    const HK_VISUAL_CYCLE: i32 = 77;
    const ACTIVE_BORDER_HOLD_MS: u64 = 3100;

    const CMD_MODE_AMBIENT: usize = 101;
    const CMD_MODE_CURSOR: usize = 102;
    const CMD_MODE_BORDER: usize = 103;
    const CMD_MODE_OFF: usize = 104;
    const CMD_TOGGLE_BAR: usize = 105;
    const CMD_TOGGLE_RECORD: usize = 106;

    enum HudCmd {
        Pulse(AmbientPhase),
        RefreshMode,
        HideBorder,
        Shutdown,
    }

    struct EdgeShared {
        color_bgr: u32,
    }

    pub struct WindowsAmbientHud {
        tx: Sender<HudCmd>,
        alive: Arc<AtomicBool>,
        done_rx: Arc<Mutex<Receiver<()>>>,
    }

    impl WindowsAmbientHud {
        pub fn start() -> Option<Self> {
            let (tx, rx) = channel::<HudCmd>();
            let alive = Arc::new(AtomicBool::new(true));
            let alive_clone = alive.clone();
            let (init_tx, init_rx) = channel::<bool>();
            let (done_tx, done_rx) = channel::<()>();

            std::thread::Builder::new()
                .name("cua-ambient-hud".into())
                .spawn(move || run_hud_loop(rx, init_tx, done_tx, alive_clone))
                .ok()?;

            match init_rx.recv_timeout(Duration::from_millis(800)) {
                Ok(true) => Some(Self {
                    tx,
                    alive,
                    done_rx: Arc::new(Mutex::new(done_rx)),
                }),
                _ => None,
            }
        }

        pub fn pulse(&self, phase: AmbientPhase) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(HudCmd::Pulse(phase));
            }
        }

        pub fn refresh_mode(&self) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(HudCmd::RefreshMode);
            }
        }

        pub fn hide_border(&self) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(HudCmd::HideBorder);
            }
        }

        /// Send `HudCmd::Shutdown` and wait (bounded) until the HUD thread has called
        /// `Shell_NotifyIconW(NIM_DELETE)` so no ghost tray icon survives process exit.
        pub fn shutdown(&self) {
            if !self.alive.load(Ordering::SeqCst) {
                return;
            }
            let _ = self.tx.send(HudCmd::Shutdown);
            if let Ok(rx) = self.done_rx.lock() {
                let _ = rx.recv_timeout(Duration::from_millis(600));
            }
        }
    }

    impl Drop for WindowsAmbientHud {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn write_wide_fixed<const N: usize>(dst: &mut [u16; N], text: &str) {
        dst.fill(0);
        for (i, ch) in text.encode_utf16().take(N.saturating_sub(1)).enumerate() {
            dst[i] = ch;
        }
    }

    unsafe fn make_nid(hwnd: HWND) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_TIP | NIF_GUID,
            uCallbackMessage: WM_TRAYICON,
            guidItem: TRAY_ICON_GUID,
            ..Default::default()
        };
        if let Ok(icon) = LoadIconW(None, IDI_APPLICATION) {
            nid.hIcon = icon;
            nid.uFlags |= NIF_ICON;
        }
        let mode = control::current_visual_mode();
        let notice = super::tray_update_notice();
        let tip = super::format_tray_tooltip(
            env!("CARGO_PKG_VERSION"),
            mode.label_zh(),
            notice.as_deref(),
        );
        write_wide_fixed(&mut nid.szTip, &tip);
        nid
    }

    fn run_hud_loop(
        rx: Receiver<HudCmd>,
        init_tx: Sender<bool>,
        done_tx: Sender<()>,
        alive: Arc<AtomicBool>,
    ) {
        let shared = Arc::new(Mutex::new(EdgeShared {
            color_bgr: phase_bgr_color(AmbientPhase::Active),
        }));

        unsafe {
            let edge_class: Vec<u16> = "CUA_Aurora_Edge\0".encode_utf16().collect();
            let host_class: Vec<u16> = "CUA_Tray_Host\0".encode_utf16().collect();

            let edge_wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(edge_wnd_proc),
                hInstance: windows::Win32::Foundation::HINSTANCE(core::ptr::null_mut()),
                lpszClassName: PCWSTR(edge_class.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&edge_wc);

            let host_wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_wnd_proc),
                hInstance: windows::Win32::Foundation::HINSTANCE(core::ptr::null_mut()),
                lpszClassName: PCWSTR(host_class.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&host_wc);

            let host_hwnd = match CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(host_class.as_ptr()),
                PCWSTR(host_class.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            ) {
                Ok(h) if !h.0.is_null() => h,
                _ => {
                    let _ = init_tx.send(false);
                    alive.store(false, Ordering::SeqCst);
                    return;
                }
            };

            // Global singleton mutex so multiple `cua-hub.exe serve` instances (HTTP,
            // SSE, stdio) mount at most ONE shared Windows System Tray switch & Ctrl+Alt+V
            // hotkey while all processes still render their own click-through visual HUD.
            let mutex_name: Vec<u16> = "Local\\CUA_Hub_Tray_Singleton_v1\0"
                .encode_utf16()
                .collect();
            let mut tray_mutex: Option<HANDLE> = None;
            let mut tray_added = false;
            let mut hotkey_registered = false;
            if let Ok(h_mutex) = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) {
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    tray_mutex = Some(h_mutex);
                    // Purge any stale icon left by a previous owner that died before
                    // running NIM_DELETE (e.g. TerminateProcess via kill_on_drop).
                    let stale_nid = make_nid(host_hwnd);
                    let _ = Shell_NotifyIconW(NIM_DELETE, &stale_nid);
                    let nid = make_nid(host_hwnd);
                    tray_added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
                    hotkey_registered = RegisterHotKey(
                        Some(host_hwnd),
                        HK_VISUAL_CYCLE,
                        MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                        u32::from('V' as u16),
                    )
                    .is_ok();
                } else {
                    // Close non-owner handle immediately so another process can take over
                    // tray ownership cleanly if the current owner exits later.
                    let _ = CloseHandle(h_mutex);
                }
            }

            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let strips = compute_edge_strips(screen_w, screen_h, EDGE_THICKNESS);
            let edge_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;

            let mut edges: Vec<HWND> = Vec::with_capacity(4);
            for (x, y, w, h) in strips {
                if let Ok(eh) = CreateWindowExW(
                    edge_style,
                    PCWSTR(edge_class.as_ptr()),
                    PCWSTR(edge_class.as_ptr()),
                    WS_POPUP,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    None,
                    None,
                ) {
                    if !eh.0.is_null() {
                        let ptr = Box::into_raw(Box::new(shared.clone()));
                        SetWindowLongPtrW(eh, GWLP_USERDATA, ptr as isize);
                        let _ = SetLayeredWindowAttributes(eh, COLORREF(0), 150, LWA_ALPHA);
                        let _ = SetWindowDisplayAffinity(eh, WDA_EXCLUDEFROMCAPTURE);
                        edges.push(eh);
                    }
                }
            }

            let _ = SetTimer(Some(host_hwnd), 1, 55, None);
            let _ = init_tx.send(true);

            let mut border_shown = false;
            let mut phase = AmbientPhase::Active;
            let mut last_pulse: Option<Instant> = None;
            let mut tick: u8 = 32;
            let mut msg = MSG::default();

            'pump: loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_CLOSE
                        || msg.message == WM_DESTROY
                        || msg.message == WM_QUIT
                    {
                        break 'pump;
                    }
                    if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HK_VISUAL_CYCLE {
                        let prefs = crate::supervise::cycle_visual_mode_interactive();
                        if tray_added {
                            let updated = make_nid(host_hwnd);
                            let _ = Shell_NotifyIconW(NIM_MODIFY, &updated);
                        }
                        if prefs.visual_mode.shows_border() {
                            last_pulse = Some(Instant::now());
                        }
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let mut channel_done = false;
                loop {
                    match rx.try_recv() {
                        Ok(HudCmd::Shutdown) => {
                            channel_done = true;
                            break;
                        }
                        Ok(HudCmd::Pulse(new_phase)) => {
                            phase = new_phase;
                            last_pulse = Some(Instant::now());
                            if let Ok(mut s) = shared.lock() {
                                s.color_bgr = phase_bgr_color(phase);
                            }
                            for &eh in &edges {
                                let _ = InvalidateRect(Some(eh), None, false);
                            }
                        }
                        Ok(HudCmd::RefreshMode) => {
                            if tray_added {
                                let updated = make_nid(host_hwnd);
                                let _ = Shell_NotifyIconW(NIM_MODIFY, &updated);
                            }
                        }
                        Ok(HudCmd::HideBorder) => {
                            last_pulse = None;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            channel_done = true;
                            break;
                        }
                    }
                }
                if channel_done {
                    break 'pump;
                }

                // Auto-elevate border phase while demo recording is active.
                let effective_phase = if crate::recorder::is_recording() {
                    AmbientPhase::Recording
                } else {
                    phase
                };
                if let Ok(mut s) = shared.lock() {
                    let target_bgr = phase_bgr_color(effective_phase);
                    if s.color_bgr != target_bgr {
                        s.color_bgr = target_bgr;
                        for &eh in &edges {
                            let _ = InvalidateRect(Some(eh), None, false);
                        }
                    }
                }

                let active_window = crate::recorder::is_recording()
                    || last_pulse
                        .map(|t| {
                            let hold = if effective_phase == AmbientPhase::WaitingHuman {
                                12_000
                            } else {
                                ACTIVE_BORDER_HOLD_MS
                            };
                            t.elapsed() < Duration::from_millis(hold)
                        })
                        .unwrap_or(false);

                let should_show = control::visual_border_enabled() && active_window;
                if should_show != border_shown {
                    for &eh in &edges {
                        let _ = ShowWindow(
                            eh,
                            if should_show {
                                SW_SHOWNOACTIVATE
                            } else {
                                SW_HIDE
                            },
                        );
                    }
                    border_shown = should_show;
                }

                if border_shown {
                    tick = tick.wrapping_add(5);
                    let alpha = breathing_alpha(tick);
                    for &eh in &edges {
                        let _ = SetLayeredWindowAttributes(eh, COLORREF(0), alpha, LWA_ALPHA);
                    }
                }

                std::thread::sleep(Duration::from_millis(28));
            }

            if hotkey_registered {
                let _ = UnregisterHotKey(Some(host_hwnd), HK_VISUAL_CYCLE);
            }
            let _ = KillTimer(Some(host_hwnd), 1);
            if tray_added {
                let nid_del = make_nid(host_hwnd);
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid_del);
            }
            if let Some(h_mutex) = tray_mutex {
                let _ = CloseHandle(h_mutex);
            }
            for eh in edges {
                let _ = DestroyWindow(eh);
            }
            let _ = DestroyWindow(host_hwnd);
            let _ = done_tx.send(());
            alive.store(false, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn edge_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Arc<Mutex<EdgeShared>>;
        match msg {
            WM_PAINT => {
                let color = if !ptr.is_null() {
                    (&*ptr)
                        .lock()
                        .map(|s| s.color_bgr)
                        .unwrap_or(phase_bgr_color(AmbientPhase::Active))
                } else {
                    phase_bgr_color(AmbientPhase::Active)
                };
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.0.is_null() {
                    let brush = CreateSolidBrush(COLORREF(color));
                    FillRect(hdc, &ps.rcPaint, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    let _ = Box::from_raw(ptr);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn show_tray_context_menu(hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let cur = control::current_visual_mode();
        let flag_for = |m: VisualMode| MF_STRING | if cur == m { MF_CHECKED } else { MF_UNCHECKED };

        let items: &[(usize, VisualMode, &str)] = &[
            (
                CMD_MODE_AMBIENT,
                VisualMode::Ambient,
                "极光边线 + 虚拟第2指针 (推荐)\0",
            ),
            (CMD_MODE_CURSOR, VisualMode::CursorOnly, "仅虚拟第2指针\0"),
            (
                CMD_MODE_BORDER,
                VisualMode::BorderOnly,
                "仅四边极光呼吸线\0",
            ),
            (CMD_MODE_OFF, VisualMode::Off, "关闭全部视觉提示\0"),
        ];
        for &(id, mode, label) in items {
            let wide: Vec<u16> = label.encode_utf16().collect();
            let _ = AppendMenuW(menu, flag_for(mode), id, PCWSTR(wide.as_ptr()));
        }

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let bar_label: Vec<u16> = "显/隐顶部完整控制条 (Ctrl+Alt+O)\0"
            .encode_utf16()
            .collect();
        let _ = AppendMenuW(
            menu,
            MF_STRING
                | if crate::supervise::is_bar_visible() {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            CMD_TOGGLE_BAR,
            PCWSTR(bar_label.as_ptr()),
        );

        let rec_str = if crate::recorder::is_recording() {
            "■ 停止人类演示录制 (Ctrl+Alt+R)\0"
        } else {
            "● 开始人类演示录制 (Ctrl+Alt+R)\0"
        };
        let rec_wide: Vec<u16> = rec_str.encode_utf16().collect();
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_TOGGLE_RECORD,
            PCWSTR(rec_wide.as_ptr()),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);

        match chosen {
            CMD_MODE_AMBIENT => {
                crate::supervise::apply_visual_mode_interactive(VisualMode::Ambient);
            }
            CMD_MODE_CURSOR => {
                crate::supervise::apply_visual_mode_interactive(VisualMode::CursorOnly);
            }
            CMD_MODE_BORDER => {
                crate::supervise::apply_visual_mode_interactive(VisualMode::BorderOnly);
            }
            CMD_MODE_OFF => {
                crate::supervise::apply_visual_mode_interactive(VisualMode::Off);
            }
            CMD_TOGGLE_BAR => {
                let next = !crate::supervise::is_bar_visible();
                crate::supervise::set_bar_visible(next);
            }
            CMD_TOGGLE_RECORD => {
                let _ = crate::supervise::toggle_recording();
            }
            _ => {}
        }
        let updated = make_nid(hwnd);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &updated);
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAYICON => {
                let ev = (lparam.0 as u32) & 0xFFFF;
                if ev == WM_LBUTTONUP {
                    let _ = crate::supervise::cycle_visual_mode_interactive();
                    let updated = make_nid(hwnd);
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &updated);
                } else if ev == WM_RBUTTONUP {
                    show_tray_context_menu(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_strips_cover_perimeter_without_overlap() {
        let [top, bottom, left, right] = compute_edge_strips(1920, 1080, 4);
        assert_eq!(top, (0, 0, 1920, 4));
        assert_eq!(bottom, (0, 1076, 1920, 4));
        assert_eq!(left, (0, 4, 4, 1072));
        assert_eq!(right, (1916, 4, 4, 1072));
    }

    #[test]
    fn breathing_alpha_stays_in_gentle_translucent_range() {
        for tick in 0..=255u8 {
            let a = breathing_alpha(tick);
            assert!((96..=208).contains(&a), "tick={tick} alpha={a}");
        }
    }

    #[test]
    fn phase_colors_are_distinct_cua_hub_accents() {
        assert_ne!(
            phase_bgr_color(AmbientPhase::Active),
            phase_bgr_color(AmbientPhase::WaitingHuman)
        );
        assert_ne!(
            phase_bgr_color(AmbientPhase::Active),
            phase_bgr_color(AmbientPhase::Recording)
        );
    }

    #[test]
    fn tray_tooltip_shows_version_and_update_notice() {
        let plain = format_tray_tooltip("0.3.7", "极光", None);
        assert!(plain.contains("cua-hub v0.3.7"), "{plain}");
        assert!(plain.encode_utf16().count() < 127);

        let with_note = format_tray_tooltip("0.3.7", "极光", Some("已更新 v0.3.8 待重启"));
        assert!(with_note.contains("v0.3.7"));
        assert!(with_note.contains("已更新 v0.3.8 待重启"));
        assert!(with_note.encode_utf16().count() < 127);
    }
}
