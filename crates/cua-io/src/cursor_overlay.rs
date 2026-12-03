//! Capture-immune floating AI cursor halo, crosshair reticle, action badge,
//! and click ripple overlay for teach/supervised mode.
//!
//! Design properties:
//! - **Never touches OS system cursor**: uses a lightweight layered topmost
//!   window with `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` so crashes never leave
//!   an altered system cursor behind and user clicks pass cleanly through.
//! - **Invisible to screen captures**: calls
//!   `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` so vision models
//!   never see the AI halo or action badge.
//! - **Zero-cost stub on non-Windows**: compiles cleanly on Linux and macOS.

pub const OVERLAY_W: i32 = 192;
pub const OVERLAY_H: i32 = 104;
pub const HOTSPOT_X: i32 = 44;
pub const HOTSPOT_Y: i32 = 44;

/// Top-left screen origin of the overlay window for cursor coordinates `(cx, cy)`.
pub fn overlay_origin_for_cursor(cx: i32, cy: i32) -> (i32, i32) {
    (cx - HOTSPOT_X, cy - HOTSPOT_Y)
}

/// Click ripple radius growing smoothly from `8` to `36` px over `progress in 0..=1`.
pub fn ripple_radius(progress: f32) -> i32 {
    let t = progress.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(2);
    (8.0 + eased * 28.0).round() as i32
}

#[cfg(windows)]
pub use imp::WindowsCursorOverlay;

#[cfg(windows)]
mod imp {
    use super::{
        overlay_origin_for_cursor, ripple_radius, HOTSPOT_X, HOTSPOT_Y, OVERLAY_H, OVERLAY_W,
    };
    use crate::control::RippleKind;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
        GetStockObject, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject, SetBkMode,
        SetTextColor, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FONT_CLIP_PRECISION,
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
        Hide,
    }

    struct OverlayState {
        visible: bool,
        pulse: u8,
        pulse_dir: bool,
        label: String,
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
                    label: label.chars().take(18).collect(),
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
                    label: label.chars().take(18).collect(),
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
                232,
                LWA_COLORKEY | LWA_ALPHA,
            );
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let raw_ptr = Box::into_raw(Box::new(state.clone()));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);

            let _ = SetTimer(Some(hwnd), 1, 33, None);
            let _ = init_tx.send(true);

            let mut msg = MSG::default();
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
                            if let Ok(mut s) = state.lock() {
                                s.label = if label.is_empty() {
                                    "操控中".to_string()
                                } else {
                                    label
                                };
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
                            if let Ok(mut s) = state.lock() {
                                s.last_activity = Instant::now();
                                if !s.visible {
                                    s.visible = true;
                                    need_show = true;
                                }
                            }
                            moved_pos = Some(overlay_origin_for_cursor(x, y));
                        }
                        CursorCmd::Ripple { x, y, kind, label } => {
                            if let Ok(mut s) = state.lock() {
                                if !label.is_empty() {
                                    s.label = label;
                                }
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
                        CursorCmd::Hide => {
                            if let Ok(mut s) = state.lock() {
                                s.visible = false;
                                s.ripple_kind = None;
                                s.ripple_started = None;
                            }
                            need_hide = true;
                            need_show = false;
                        }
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
                            if s.last_activity.elapsed() >= Duration::from_millis(950) {
                                s.visible = false;
                                s.ripple_kind = None;
                                s.ripple_started = None;
                                should_hide = true;
                            } else {
                                if s.pulse_dir {
                                    s.pulse = s.pulse.saturating_add(14);
                                    if s.pulse >= 140 {
                                        s.pulse_dir = false;
                                    }
                                } else {
                                    s.pulse = s.pulse.saturating_sub(14);
                                    if s.pulse <= 12 {
                                        s.pulse_dir = true;
                                    }
                                }
                                if let Some(started) = s.ripple_started {
                                    if started.elapsed() >= Duration::from_millis(280) {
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
                        let ripple_progress = s
                            .ripple_started
                            .map(|st| (st.elapsed().as_secs_f32() / 0.28).clamp(0.0, 1.0));
                        (s.pulse, s.label.clone(), s.ripple_kind, ripple_progress)
                    });
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.0.is_null() {
                        if let Some((pulse, label, ripple_kind, ripple_progress)) = snapshot {
                            draw_cursor_halo(hdc, pulse, &label, ripple_kind, ripple_progress);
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

    unsafe fn draw_cursor_halo(
        hdc: HDC,
        pulse: u8,
        label: &str,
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

        let null_brush = HBRUSH(GetStockObject(NULL_BRUSH).0);
        let old_brush = SelectObject(mem_dc, HGDIOBJ(null_brush.0));

        // 1. Pulsing emerald-cyan AI halo around the hotspot.
        let r = 15 + (pulse as i32 / 35);
        // BGR: cyan-emerald (#00E5B0 -> 0x00B0E500)
        let halo_color = COLORREF(0x00B0E500);
        let halo_pen = CreatePen(PS_SOLID, 2, halo_color);
        let old_pen = SelectObject(mem_dc, HGDIOBJ(halo_pen.0));
        let _ = Ellipse(
            mem_dc,
            HOTSPOT_X - r,
            HOTSPOT_Y - r,
            HOTSPOT_X + r,
            HOTSPOT_Y + r,
        );
        // 4 subtle AI reticle ticks on the ring perimeter.
        let _ = MoveToEx(mem_dc, HOTSPOT_X, HOTSPOT_Y - r - 6, None);
        let _ = LineTo(mem_dc, HOTSPOT_X, HOTSPOT_Y - r + 2);
        let _ = MoveToEx(mem_dc, HOTSPOT_X, HOTSPOT_Y + r - 2, None);
        let _ = LineTo(mem_dc, HOTSPOT_X, HOTSPOT_Y + r + 6);
        let _ = MoveToEx(mem_dc, HOTSPOT_X - r - 6, HOTSPOT_Y, None);
        let _ = LineTo(mem_dc, HOTSPOT_X - r + 2, HOTSPOT_Y);
        let _ = MoveToEx(mem_dc, HOTSPOT_X + r - 2, HOTSPOT_Y, None);
        let _ = LineTo(mem_dc, HOTSPOT_X + r + 6, HOTSPOT_Y);
        SelectObject(mem_dc, old_pen);
        let _ = DeleteObject(HGDIOBJ(halo_pen.0));

        // 2. Click / drag / scroll ripple ring(s).
        if let (Some(kind), Some(progress)) = (ripple_kind, ripple_progress) {
            let rr = ripple_radius(progress);
            let ripple_color = match kind {
                RippleKind::RightClick => COLORREF(0x0050B0FF), // amber
                RippleKind::MiddleClick => COLORREF(0x00E080FF), // magenta
                RippleKind::Drag => COLORREF(0x00FFD040),       // sky-blue
                RippleKind::Scroll => COLORREF(0x0090FF90),     // mint
                RippleKind::LeftClick | RippleKind::DoubleClick => COLORREF(0x00FFE000), // bright cyan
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
            if kind == RippleKind::DoubleClick && rr > 14 {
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
        }

        SelectObject(mem_dc, old_brush);

        // 3. Action badge pill to the right of the crosshair (`AI · <label>`).
        let pill_bg = CreateSolidBrush(COLORREF(0x00241A16));
        let pill_pen = CreatePen(PS_SOLID, 1, halo_color);
        let prev_b = SelectObject(mem_dc, HGDIOBJ(pill_bg.0));
        let prev_p = SelectObject(mem_dc, HGDIOBJ(pill_pen.0));
        let _ = RoundRect(mem_dc, 68, 28, OVERLAY_W - 4, 54, 14, 14);
        SelectObject(mem_dc, prev_b);
        SelectObject(mem_dc, prev_p);
        let _ = DeleteObject(HGDIOBJ(pill_bg.0));
        let _ = DeleteObject(HGDIOBJ(pill_pen.0));

        SetBkMode(mem_dc, TRANSPARENT);
        let font = create_overlay_font(11, FW_BOLD);
        let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
        SetTextColor(mem_dc, COLORREF(0x00FFFFFF));
        let mut badge_text: Vec<u16> = format!("AI · {label}").encode_utf16().collect();
        let mut badge_rect = RECT {
            left: 72,
            top: 29,
            right: OVERLAY_W - 8,
            bottom: 53,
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
        assert_eq!(ripple_radius(1.0), 36);
        assert!(ripple_radius(0.5) > ripple_radius(0.0));
        assert!(ripple_radius(0.5) < ripple_radius(1.0));
    }
}
