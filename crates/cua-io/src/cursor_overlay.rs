//! Capture-immune floating AI 2nd virtual pointer, target highlight ring,
//! action/thinking pill, and click/UIA/keyboard ripple overlay.
//!
//! Design properties:
//! - **100% original Win32 GDI vector geometry**: renders `cua-hub`'s own
//!   high-contrast emerald-teal twin-wing pointer with crisp white & charcoal
//!   outlines — clearly distinct on both dark CAD canvases (EPLAN) and white
//!   PLC ladder editors (SMART) with zero external bitmap/icon assets.
//! - **100% click-through & non-focus-stealing**: uses a layered topmost
//!   window with `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` so user clicks pass
//!   straight through and OS cursor/focus are never hijacked.
//! - **Invisible to screen captures**: calls
//!   `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` so vision models
//!   never see the virtual pointer or status pill.
//! - **Smooth Thinking hold**: instead of blinking out immediately after an
//!   action, transitions after `1.15s` into a calm `"AI · 衔接中…"` standby
//!   state until `2.9s` of inactivity so multi-turn LLM steps feel continuous.

pub const OVERLAY_W: i32 = 252;
pub const OVERLAY_H: i32 = 120;
pub const HOTSPOT_X: i32 = 34;
pub const HOTSPOT_Y: i32 = 34;

/// Top-left screen origin of the overlay window for target coordinates `(cx, cy)`.
pub fn overlay_origin_for_cursor(cx: i32, cy: i32) -> (i32, i32) {
    (cx - HOTSPOT_X, cy - HOTSPOT_Y)
}

/// Click / UIA ripple radius growing smoothly from `8` to `38` px over `progress in 0..=1`.
pub fn ripple_radius(progress: f32) -> i32 {
    let t = progress.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(2);
    (8.0 + eased * 30.0).round() as i32
}

/// Ease-out cubic interpolation for the async 2nd-pointer flight animation.
pub fn interpolate_flight_point(from: (i32, i32), to: (i32, i32), progress: f32) -> (i32, i32) {
    let t = progress.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(3);
    let x = from.0 as f32 + (to.0 - from.0) as f32 * eased;
    let y = from.1 as f32 + (to.1 - from.1) as f32 * eased;
    (x.round() as i32, y.round() as i32)
}

/// Original 7-vertex twin-wing geometric pointer outline anchored at `(tip_x, tip_y)`.
pub fn pointer_outer_polygon(tip_x: i32, tip_y: i32) -> [(i32, i32); 7] {
    [
        (tip_x, tip_y),
        (tip_x, tip_y + 26),
        (tip_x + 7, tip_y + 20),
        (tip_x + 12, tip_y + 30),
        (tip_x + 17, tip_y + 27),
        (tip_x + 12, tip_y + 18),
        (tip_x + 21, tip_y + 18),
    ]
}

/// Inset fill polygon for the 2nd virtual pointer anchored at `(tip_x, tip_y)`.
pub fn pointer_inner_polygon(tip_x: i32, tip_y: i32) -> [(i32, i32); 7] {
    [
        (tip_x + 2, tip_y + 4),
        (tip_x + 2, tip_y + 22),
        (tip_x + 7, tip_y + 18),
        (tip_x + 12, tip_y + 27),
        (tip_x + 14, tip_y + 26),
        (tip_x + 10, tip_y + 17),
        (tip_x + 17, tip_y + 17),
    ]
}

#[cfg(windows)]
pub use imp::WindowsCursorOverlay;

#[cfg(windows)]
mod imp {
    use super::{
        overlay_origin_for_cursor, pointer_inner_polygon, pointer_outer_polygon, ripple_radius,
        HOTSPOT_X, HOTSPOT_Y, OVERLAY_H, OVERLAY_W,
    };
    use crate::control::RippleKind;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
        GetStockObject, InvalidateRect, Polygon, RoundRect, SelectObject, SetBkMode, SetTextColor,
        DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, HBRUSH, HDC, HFONT, HGDIOBJ, NULL_BRUSH,
        PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowLongPtrW,
        KillTimer, PeekMessageW, PostQuitMessage, RegisterClassExW, SetLayeredWindowAttributes,
        SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_TOPMOST, LWA_ALPHA,
        LWA_COLORKEY, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
        WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WM_DESTROY, WM_PAINT, WM_TIMER, WNDCLASSEXW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    const ACTIVE_HOLD_MS: u64 = 1150;
    const STANDBY_HIDE_MS: u64 = 2900;
    const RIPPLE_DURATION_MS: u64 = 340;

    enum CursorCmd {
        ShowAt {
            x: i32,
            y: i32,
            label: String,
        },
        MoveTo {
            x: i32,
            y: i32,
        },
        Ripple {
            x: i32,
            y: i32,
            kind: RippleKind,
            label: String,
        },
        AnimateAction {
            from: (i32, i32),
            to: (i32, i32),
            kind: RippleKind,
            label: String,
            duration_ms: u64,
        },
        Hide,
    }

    struct FlightAnim {
        from: (i32, i32),
        to: (i32, i32),
        kind: RippleKind,
        label: String,
        started: Instant,
        duration_ms: u64,
    }

    struct OverlayState {
        visible: bool,
        pulse: u8,
        pulse_dir: bool,
        label: String,
        standby: bool,
        last_pos: (i32, i32),
        ripple_kind: Option<RippleKind>,
        ripple_started: Option<Instant>,
        last_activity: Instant,
    }

    pub struct WindowsCursorOverlay {
        tx: Sender<CursorCmd>,
        alive: Arc<AtomicBool>,
    }

    impl WindowsCursorOverlay {
        pub fn start() -> Option<Self> {
            let (tx, rx) = channel::<CursorCmd>();
            let alive = Arc::new(AtomicBool::new(true));
            let alive_clone = alive.clone();
            let (init_tx, init_rx) = channel::<bool>();

            std::thread::Builder::new()
                .name("cua-cursor-overlay".into())
                .spawn(move || run_overlay_loop(rx, init_tx, alive_clone))
                .ok()?;

            match init_rx.recv_timeout(Duration::from_millis(800)) {
                Ok(true) => Some(Self { tx, alive }),
                _ => None,
            }
        }

        pub fn show_at(&self, x: i32, y: i32, label: &str) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(CursorCmd::ShowAt {
                    x,
                    y,
                    label: label.chars().take(20).collect(),
                });
            }
        }

        pub fn move_to(&self, x: i32, y: i32) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(CursorCmd::MoveTo { x, y });
            }
        }

        pub fn trigger_ripple(&self, x: i32, y: i32, kind: RippleKind, label: &str) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(CursorCmd::Ripple {
                    x,
                    y,
                    kind,
                    label: label.chars().take(20).collect(),
                });
            }
        }

        #[allow(dead_code)]
        pub fn animate_action(
            &self,
            from: (i32, i32),
            to: (i32, i32),
            kind: RippleKind,
            label: &str,
            duration_ms: u64,
        ) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(CursorCmd::AnimateAction {
                    from,
                    to,
                    kind,
                    label: label.chars().take(20).collect(),
                    duration_ms: duration_ms.clamp(40, 600),
                });
            }
        }

        pub fn hide(&self) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(CursorCmd::Hide);
            }
        }
    }

    fn run_overlay_loop(rx: Receiver<CursorCmd>, init_tx: Sender<bool>, alive: Arc<AtomicBool>) {
        let state = Arc::new(Mutex::new(OverlayState {
            visible: false,
            pulse: 0,
            pulse_dir: true,
            label: "就绪".to_string(),
            standby: false,
            last_pos: (320, 240),
            ripple_kind: None,
            ripple_started: None,
            last_activity: Instant::now(),
        }));

        unsafe {
            let class_name: Vec<u16> = "CUA_AI_Cursor_Halo\0".encode_utf16().collect();
            let wnd_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(overlay_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: windows::Win32::Foundation::HINSTANCE(core::ptr::null_mut()),
                hIcon: windows::Win32::UI::WindowsAndMessaging::HICON(core::ptr::null_mut()),
                hCursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR(core::ptr::null_mut()),
                hbrBackground: HBRUSH(core::ptr::null_mut()),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                hIconSm: windows::Win32::UI::WindowsAndMessaging::HICON(core::ptr::null_mut()),
            };
            RegisterClassExW(&wnd_class);

            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;

            let hwnd = match CreateWindowExW(
                ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                WS_POPUP,
                0,
                0,
                OVERLAY_W,
                OVERLAY_H,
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

            let _ = SetLayeredWindowAttributes(
                hwnd,
                COLORREF(0x00000000),
                238,
                LWA_COLORKEY | LWA_ALPHA,
            );
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let raw_ptr = Box::into_raw(Box::new(state.clone()));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);

            let _ = SetTimer(Some(hwnd), 1, 33, None);
            let _ = init_tx.send(true);

            let mut msg = MSG::default();
            let mut active_flight: Option<FlightAnim> = None;
            'event_loop: loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_CLOSE || msg.message == WM_DESTROY {
                        break 'event_loop;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let mut moved_pos: Option<(i32, i32)> = None;
                let mut need_show = false;
                let mut need_hide = false;
                let mut dirty = false;

                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        CursorCmd::ShowAt { x, y, label } => {
                            active_flight = None;
                            if let Ok(mut s) = state.lock() {
                                s.label = if label.is_empty() {
                                    "操控中".to_string()
                                } else {
                                    label
                                };
                                s.standby = false;
                                s.last_pos = (x, y);
                                s.last_activity = Instant::now();
                                if !s.visible {
                                    s.visible = true;
                                    need_show = true;
                                }
                            }
                            moved_pos = Some(overlay_origin_for_cursor(x, y));
                            dirty = true;
                        }
                        CursorCmd::MoveTo { x, y } => {
                            active_flight = None;
                            if let Ok(mut s) = state.lock() {
                                s.standby = false;
                                s.last_pos = (x, y);
                                s.last_activity = Instant::now();
                                if !s.visible {
                                    s.visible = true;
                                    need_show = true;
                                }
                            }
                            moved_pos = Some(overlay_origin_for_cursor(x, y));
                        }
                        CursorCmd::Ripple { x, y, kind, label } => {
                            active_flight = None;
                            if let Ok(mut s) = state.lock() {
                                if !label.is_empty() {
                                    s.label = label;
                                }
                                s.standby = false;
                                s.last_pos = (x, y);
                                s.ripple_kind = Some(kind);
                                s.ripple_started = Some(Instant::now());
                                s.last_activity = Instant::now();
                                if !s.visible {
                                    s.visible = true;
                                    need_show = true;
                                }
                            }
                            moved_pos = Some(overlay_origin_for_cursor(x, y));
                            dirty = true;
                        }
                        CursorCmd::AnimateAction {
                            from,
                            to,
                            kind,
                            label,
                            duration_ms,
                        } => {
                            if let Ok(mut s) = state.lock() {
                                if !label.is_empty() {
                                    s.label = label.clone();
                                }
                                s.standby = false;
                                s.last_pos = from;
                                s.last_activity = Instant::now();
                                if !s.visible {
                                    s.visible = true;
                                    need_show = true;
                                }
                            }
                            moved_pos = Some(overlay_origin_for_cursor(from.0, from.1));
                            dirty = true;
                            active_flight = Some(FlightAnim {
                                from,
                                to,
                                kind,
                                label,
                                started: Instant::now(),
                                duration_ms: duration_ms.max(1),
                            });
                        }
                        CursorCmd::Hide => {
                            active_flight = None;
                            if let Ok(mut s) = state.lock() {
                                s.visible = false;
                                s.standby = false;
                                s.ripple_kind = None;
                                s.ripple_started = None;
                            }
                            need_hide = true;
                            need_show = false;
                        }
                    }
                }

                if let Some(ref flight) = active_flight {
                    let elapsed = flight.started.elapsed().as_millis() as f32;
                    let progress = (elapsed / flight.duration_ms as f32).clamp(0.0, 1.0);
                    let (px, py) =
                        super::interpolate_flight_point(flight.from, flight.to, progress);
                    moved_pos = Some(overlay_origin_for_cursor(px, py));
                    if progress >= 1.0 {
                        if let Ok(mut s) = state.lock() {
                            if !flight.label.is_empty() {
                                s.label = flight.label.clone();
                            }
                            s.last_pos = flight.to;
                            s.ripple_kind = Some(flight.kind);
                            s.ripple_started = Some(Instant::now());
                            s.last_activity = Instant::now();
                        }
                        dirty = true;
                        active_flight = None;
                    }
                }

                if let Some((ox, oy)) = moved_pos {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        ox,
                        oy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                if need_show {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                } else if need_hide {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                if dirty {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }

                std::thread::sleep(Duration::from_millis(12));
            }

            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            alive.store(false, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Arc<Mutex<OverlayState>>;
        match msg {
            WM_TIMER => {
                if !ptr.is_null() {
                    let arc = &*ptr;
                    let mut should_hide = false;
                    let mut should_repaint = false;
                    if let Ok(mut s) = arc.lock() {
                        if s.visible {
                            let elapsed_ms = s.last_activity.elapsed().as_millis() as u64;
                            if elapsed_ms >= STANDBY_HIDE_MS
                                || !crate::control::visual_cursor_enabled()
                            {
                                s.visible = false;
                                s.standby = false;
                                s.ripple_kind = None;
                                s.ripple_started = None;
                                should_hide = true;
                            } else {
                                if elapsed_ms >= ACTIVE_HOLD_MS && !s.standby {
                                    s.standby = true;
                                }
                                if s.pulse_dir {
                                    s.pulse = s.pulse.saturating_add(12);
                                    if s.pulse >= 140 {
                                        s.pulse_dir = false;
                                    }
                                } else {
                                    s.pulse = s.pulse.saturating_sub(12);
                                    if s.pulse <= 12 {
                                        s.pulse_dir = true;
                                    }
                                }
                                if let Some(started) = s.ripple_started {
                                    if started.elapsed()
                                        >= Duration::from_millis(RIPPLE_DURATION_MS)
                                    {
                                        s.ripple_kind = None;
                                        s.ripple_started = None;
                                    }
                                }
                                should_repaint = true;
                            }
                        }
                    }
                    if should_hide {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    } else if should_repaint {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                if !ptr.is_null() {
                    let arc = &*ptr;
                    let snapshot = arc.lock().ok().map(|s| {
                        let ripple_progress = s.ripple_started.map(|st| {
                            (st.elapsed().as_secs_f32() / (RIPPLE_DURATION_MS as f32 / 1000.0))
                                .clamp(0.0, 1.0)
                        });
                        let shown_label = if s.standby {
                            "衔接中…".to_string()
                        } else {
                            s.label.clone()
                        };
                        (
                            s.pulse,
                            shown_label,
                            s.standby,
                            s.ripple_kind,
                            ripple_progress,
                        )
                    });
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.0.is_null() {
                        if let Some((pulse, label, standby, ripple_kind, ripple_progress)) =
                            snapshot
                        {
                            draw_virtual_pointer(
                                hdc,
                                pulse,
                                &label,
                                standby,
                                ripple_kind,
                                ripple_progress,
                            );
                        }
                        let _ = EndPaint(hwnd, &ps);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    let _ = Box::from_raw(ptr);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn to_points(coords: &[(i32, i32); 7]) -> [POINT; 7] {
        coords.map(|(x, y)| POINT { x, y })
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_virtual_pointer(
        hdc: HDC,
        pulse: u8,
        label: &str,
        standby: bool,
        ripple_kind: Option<RippleKind>,
        ripple_progress: Option<f32>,
    ) {
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let mem_bmp = CreateCompatibleBitmap(hdc, OVERLAY_W, OVERLAY_H);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

        // Fill black colorkey (0x000000 -> 100% transparent).
        let black = CreateSolidBrush(COLORREF(0x00000000));
        let full = RECT {
            left: 0,
            top: 0,
            right: OVERLAY_W,
            bottom: OVERLAY_H,
        };
        FillRect(mem_dc, &full, black);
        let _ = DeleteObject(HGDIOBJ(black.0));

        // Signature cua-hub emerald-teal accent (`#00E4A0` -> BGR `0x00A0E400`),
        // shifting to warm amber on right-click or sky-cyan on keyboard/UIA invoke.
        let accent_color = match ripple_kind {
            Some(RippleKind::RightClick) => COLORREF(0x0000B8FF),
            Some(RippleKind::Keyboard) => COLORREF(0x00FFD438),
            Some(RippleKind::UiaInvoke) => COLORREF(0x00C8F000),
            _ if standby => COLORREF(0x0078B400),
            _ => COLORREF(0x00A0E400),
        };

        let null_brush = HBRUSH(GetStockObject(NULL_BRUSH).0);
        let old_brush = SelectObject(mem_dc, HGDIOBJ(null_brush.0));

        // 1. Expanding click / UIA / keyboard ripple ring(s) around hotspot.
        if let (Some(kind), Some(progress)) = (ripple_kind, ripple_progress) {
            let rr = ripple_radius(progress);
            let ripple_color = match kind {
                RippleKind::RightClick => COLORREF(0x0040B8FF),
                RippleKind::MiddleClick => COLORREF(0x00E080FF),
                RippleKind::Drag => COLORREF(0x00FFD040),
                RippleKind::Scroll => COLORREF(0x0090FF90),
                RippleKind::Keyboard => COLORREF(0x00FFE460),
                RippleKind::UiaInvoke => COLORREF(0x00B8FF20),
                RippleKind::LeftClick | RippleKind::DoubleClick => COLORREF(0x00C0FF30),
            };
            let rpen = CreatePen(PS_SOLID, 2, ripple_color);
            let prev_p = SelectObject(mem_dc, HGDIOBJ(rpen.0));
            let _ = Ellipse(
                mem_dc,
                HOTSPOT_X - rr,
                HOTSPOT_Y - rr,
                HOTSPOT_X + rr,
                HOTSPOT_Y + rr,
            );
            if matches!(kind, RippleKind::DoubleClick | RippleKind::UiaInvoke) && rr > 14 {
                let inner = rr - 7;
                let _ = Ellipse(
                    mem_dc,
                    HOTSPOT_X - inner,
                    HOTSPOT_Y - inner,
                    HOTSPOT_X + inner,
                    HOTSPOT_Y + inner,
                );
            }
            SelectObject(mem_dc, prev_p);
            let _ = DeleteObject(HGDIOBJ(rpen.0));
        } else {
            // Subtle breathing hotspot ring so the exact landing pixel is unmistakable.
            let r = 9 + (pulse as i32 / 48);
            let halo_pen = CreatePen(PS_SOLID, 2, accent_color);
            let prev_p = SelectObject(mem_dc, HGDIOBJ(halo_pen.0));
            let _ = Ellipse(
                mem_dc,
                HOTSPOT_X - r,
                HOTSPOT_Y - r,
                HOTSPOT_X + r,
                HOTSPOT_Y + r,
            );
            SelectObject(mem_dc, prev_p);
            let _ = DeleteObject(HGDIOBJ(halo_pen.0));
        }

        SelectObject(mem_dc, old_brush);

        // 2. Original high-contrast 2nd Virtual Pointer (charcoal shadow + pure white
        //    outline + vivid emerald-teal core) so it pops on both black & white UIs.
        let shadow_pts = to_points(&pointer_outer_polygon(HOTSPOT_X + 1, HOTSPOT_Y + 1));
        let shadow_brush = CreateSolidBrush(COLORREF(0x00141410));
        let shadow_pen = CreatePen(PS_SOLID, 2, COLORREF(0x00141410));
        let pb = SelectObject(mem_dc, HGDIOBJ(shadow_brush.0));
        let pp = SelectObject(mem_dc, HGDIOBJ(shadow_pen.0));
        let _ = Polygon(mem_dc, &shadow_pts);
        SelectObject(mem_dc, pb);
        SelectObject(mem_dc, pp);
        let _ = DeleteObject(HGDIOBJ(shadow_brush.0));
        let _ = DeleteObject(HGDIOBJ(shadow_pen.0));

        let outer_pts = to_points(&pointer_outer_polygon(HOTSPOT_X, HOTSPOT_Y));
        let white_brush = CreateSolidBrush(COLORREF(0x00FFFFFF));
        let white_pen = CreatePen(PS_SOLID, 1, COLORREF(0x00FFFFFF));
        let pb = SelectObject(mem_dc, HGDIOBJ(white_brush.0));
        let pp = SelectObject(mem_dc, HGDIOBJ(white_pen.0));
        let _ = Polygon(mem_dc, &outer_pts);
        SelectObject(mem_dc, pb);
        SelectObject(mem_dc, pp);
        let _ = DeleteObject(HGDIOBJ(white_brush.0));
        let _ = DeleteObject(HGDIOBJ(white_pen.0));

        let inner_pts = to_points(&pointer_inner_polygon(HOTSPOT_X, HOTSPOT_Y));
        let core_brush = CreateSolidBrush(accent_color);
        let core_pen = CreatePen(PS_SOLID, 1, accent_color);
        let pb = SelectObject(mem_dc, HGDIOBJ(core_brush.0));
        let pp = SelectObject(mem_dc, HGDIOBJ(core_pen.0));
        let _ = Polygon(mem_dc, &inner_pts);
        SelectObject(mem_dc, pb);
        SelectObject(mem_dc, pp);
        let _ = DeleteObject(HGDIOBJ(core_brush.0));
        let _ = DeleteObject(HGDIOBJ(core_pen.0));

        // 3. Follow-along compact status capsule (`AI · <label>`) offset down-right of pointer.
        let pill_bg_color = if standby {
            COLORREF(0x001C1612)
        } else {
            COLORREF(0x00261E16)
        };
        let pill_bg = CreateSolidBrush(pill_bg_color);
        let pill_pen = CreatePen(PS_SOLID, 1, accent_color);
        let prev_b = SelectObject(mem_dc, HGDIOBJ(pill_bg.0));
        let prev_p = SelectObject(mem_dc, HGDIOBJ(pill_pen.0));
        let _ = RoundRect(mem_dc, 58, 52, OVERLAY_W - 6, 80, 14, 14);
        SelectObject(mem_dc, prev_b);
        SelectObject(mem_dc, prev_p);
        let _ = DeleteObject(HGDIOBJ(pill_bg.0));
        let _ = DeleteObject(HGDIOBJ(pill_pen.0));

        SetBkMode(mem_dc, TRANSPARENT);
        let font = create_overlay_font(12, FW_BOLD);
        let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
        SetTextColor(
            mem_dc,
            if standby {
                COLORREF(0x00D8E8D8)
            } else {
                COLORREF(0x00FFFFFF)
            },
        );
        let mut badge_text: Vec<u16> = format!("AI · {label}").encode_utf16().collect();
        let mut badge_rect = RECT {
            left: 64,
            top: 53,
            right: OVERLAY_W - 10,
            bottom: 79,
        };
        DrawTextW(
            mem_dc,
            &mut badge_text,
            &mut badge_rect,
            DT_CENTER | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER,
        );
        SelectObject(mem_dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));

        let _ = BitBlt(hdc, 0, 0, OVERLAY_W, OVERLAY_H, Some(mem_dc), 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
        let _ = DeleteDC(mem_dc);
    }

    unsafe fn create_overlay_font(
        pt_size: i32,
        weight: windows::Win32::Graphics::Gdi::FONT_WEIGHT,
    ) -> HFONT {
        let font_name: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
        CreateFontW(
            -pt_size,
            0,
            0,
            0,
            weight.0 as i32,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(2),
            0,
            PCWSTR(font_name.as_ptr()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_origin_centers_hotspot_at_cursor() {
        assert_eq!(
            overlay_origin_for_cursor(500, 300),
            (500 - HOTSPOT_X, 300 - HOTSPOT_Y)
        );
        assert_eq!(overlay_origin_for_cursor(0, 0), (-HOTSPOT_X, -HOTSPOT_Y));
    }

    #[test]
    fn ripple_radius_expands_monotonically_within_bounds() {
        assert_eq!(ripple_radius(0.0), 8);
        assert_eq!(ripple_radius(1.0), 38);
        assert!(ripple_radius(0.5) > ripple_radius(0.0));
        assert!(ripple_radius(0.5) < ripple_radius(1.0));
    }

    #[test]
    fn pointer_polygons_anchor_at_tip_and_stay_in_overlay_bounds() {
        let outer = pointer_outer_polygon(HOTSPOT_X, HOTSPOT_Y);
        let inner = pointer_inner_polygon(HOTSPOT_X, HOTSPOT_Y);
        assert_eq!(outer[0], (HOTSPOT_X, HOTSPOT_Y));
        for (x, y) in outer.into_iter().chain(inner) {
            assert!((0..OVERLAY_W).contains(&x), "x={x} out of bounds");
            assert!((0..OVERLAY_H).contains(&y), "y={y} out of bounds");
        }
    }
}
