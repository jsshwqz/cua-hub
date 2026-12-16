//! Native click-through, capture-immune screen annotation overlay (`annotate`).
//!
//! Renders teaching callouts (`box`, `circle`, `arrow`, `step 1..N`, `card`)
//! directly over the desktop without stealing focus (`WS_EX_NOACTIVATE`),
//! without blocking mouse clicks (`WS_EX_TRANSPARENT`), and completely
//! invisible to screen captures (`WDA_EXCLUDEFROMCAPTURE`).
//!
//! Security invariants:
//! - Never draws over password fields (`UIA_IsPasswordPropertyId`) or protected
//!   credential-manager / vault windows.
//! - Pressing physical `Esc` clears all annotations immediately.

use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// Supported geometric annotation primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationKind {
    Box,
    Circle,
    Arrow,
    Step,
    Card,
}

/// One annotation item anchored to screen-space physical coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationItem {
    pub kind: AnnotationKind,
    /// Bounding rectangle `(x, y, width, height)` in physical screen pixels.
    pub rect: (i32, i32, i32, i32),
    /// Optional target endpoint for `Arrow` annotations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_point: Option<(i32, i32)>,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_number: Option<u32>,
    /// RGB hex color (default emerald-teal `0x10B981`).
    #[serde(default = "default_color_rgb")]
    pub color_rgb: u32,
}

fn default_color_rgb() -> u32 {
    0x10B981
}

/// Parse an annotation primitive kind string (`box`, `circle`, `arrow`, `step`, `card`).
pub fn parse_annotation_kind(raw: &str) -> Option<AnnotationKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "box" | "rect" | "rectangle" => Some(AnnotationKind::Box),
        "circle" | "oval" | "ring" => Some(AnnotationKind::Circle),
        "arrow" | "pointer" => Some(AnnotationKind::Arrow),
        "step" | "badge" | "number" => Some(AnnotationKind::Step),
        "card" | "label" | "callout" => Some(AnnotationKind::Card),
        _ => None,
    }
}

const PROTECTED_APPS: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "lastpass",
    "dashlane",
    "enpass",
    "keychain",
    "credential",
    "vault",
];

/// Security guard: refuses drawing annotations over password inputs
/// (`UIA_IsPasswordPropertyId`) or protected credential/vault windows.
pub fn validate_annotation_target(is_password: bool, app_or_title: &str) -> Result<(), String> {
    if is_password {
        return Err("refused to annotate password field (IsPassword=true)".to_string());
    }
    let lower = app_or_title.to_ascii_lowercase();
    if PROTECTED_APPS.iter().any(|p| lower.contains(p)) {
        return Err(format!(
            "refused to annotate protected application `{app_or_title}`"
        ));
    }
    Ok(())
}

static ACTIVE_ITEMS: OnceLock<Mutex<Vec<AnnotationItem>>> = OnceLock::new();

fn active_items_store() -> &'static Mutex<Vec<AnnotationItem>> {
    ACTIVE_ITEMS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Number of currently active annotations.
pub fn active_annotation_count() -> usize {
    active_items_store().lock().map(|g| g.len()).unwrap_or(0)
}

/// Display one or more annotations on the click-through capture-immune overlay.
pub fn draw_annotations(items: Vec<AnnotationItem>) -> Result<usize, String> {
    if items.is_empty() {
        clear_annotations();
        return Ok(0);
    }
    let count = items.len();
    if let Ok(mut guard) = active_items_store().lock() {
        *guard = items.clone();
    }
    #[cfg(windows)]
    {
        imp::publish_annotations(items);
    }
    Ok(count)
}

/// Clear all active screen annotations immediately.
pub fn clear_annotations() {
    if let Ok(mut guard) = active_items_store().lock() {
        guard.clear();
    }
    #[cfg(windows)]
    {
        imp::clear_overlay();
    }
}

#[cfg(windows)]
mod imp {
    use super::{AnnotationItem, AnnotationKind};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse,
        EndPaint, FillRect, GetStockObject, InvalidateRect, LineTo, MoveToEx, Rectangle, RoundRect,
        SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
        FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, HBRUSH, HGDIOBJ,
        NULL_BRUSH, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
        GetWindowLongPtrW, KillTimer, PeekMessageW, PostQuitMessage, RegisterClassExW,
        SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW,
        ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, LWA_ALPHA,
        LWA_COLORKEY, MSG, PM_REMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE,
        WM_DESTROY, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    enum AnnotateCmd {
        Set(Vec<AnnotationItem>),
        Clear,
    }

    static OVERLAY_TX: OnceLock<Option<Sender<AnnotateCmd>>> = OnceLock::new();

    fn overlay_sender() -> Option<&'static Sender<AnnotateCmd>> {
        OVERLAY_TX
            .get_or_init(|| {
                let (tx, rx) = channel::<AnnotateCmd>();
                let (init_tx, init_rx) = channel::<bool>();
                std::thread::Builder::new()
                    .name("cua-annotate-overlay".into())
                    .spawn(move || run_annotate_loop(rx, init_tx))
                    .ok()?;
                match init_rx.recv_timeout(Duration::from_millis(800)) {
                    Ok(true) => Some(tx),
                    _ => None,
                }
            })
            .as_ref()
    }

    pub fn publish_annotations(items: Vec<AnnotationItem>) {
        if let Some(tx) = overlay_sender() {
            let _ = tx.send(AnnotateCmd::Set(items));
        }
    }

    pub fn clear_overlay() {
        if let Some(tx) = overlay_sender() {
            let _ = tx.send(AnnotateCmd::Clear);
        }
    }

    struct AnnotateState {
        origin_x: i32,
        origin_y: i32,
        items: Vec<AnnotationItem>,
    }

    fn rgb_to_colorref(rgb: u32) -> COLORREF {
        let r = (rgb >> 16) & 0xFF;
        let g = (rgb >> 8) & 0xFF;
        let b = rgb & 0xFF;
        COLORREF((b << 16) | (g << 8) | r)
    }

    fn run_annotate_loop(rx: Receiver<AnnotateCmd>, init_tx: Sender<bool>) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1920);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1080);

            let state = Arc::new(Mutex::new(AnnotateState {
                origin_x: vx,
                origin_y: vy,
                items: Vec::new(),
            }));

            let class_name: Vec<u16> = "CUA_Annotate_Overlay\0".encode_utf16().collect();
            let wnd_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(annotate_wnd_proc),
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
                vx,
                vy,
                vw,
                vh,
                None,
                None,
                None,
                None,
            ) {
                Ok(h) if !h.0.is_null() => h,
                _ => {
                    let _ = init_tx.send(false);
                    return;
                }
            };

            let _ = SetLayeredWindowAttributes(
                hwnd,
                COLORREF(0x00000000),
                240,
                LWA_COLORKEY | LWA_ALPHA,
            );
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let raw_ptr = Box::into_raw(Box::new(state.clone()));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
            let _ = SetTimer(Some(hwnd), 1, 33, None);
            let _ = init_tx.send(true);

            let mut msg = MSG::default();
            let mut visible = false;
            'event_loop: loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_CLOSE || msg.message == WM_DESTROY {
                        break 'event_loop;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                // Physical Esc clears active annotations immediately.
                if visible && ((GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16) & 0x8000 != 0) {
                    if let Ok(mut s) = state.lock() {
                        s.items.clear();
                    }
                    super::clear_annotations();
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    visible = false;
                }

                let mut dirty = false;
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        AnnotateCmd::Set(items) => {
                            let has_items = !items.is_empty();
                            if let Ok(mut s) = state.lock() {
                                s.items = items;
                            }
                            if has_items {
                                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                                visible = true;
                                dirty = true;
                            } else {
                                let _ = ShowWindow(hwnd, SW_HIDE);
                                visible = false;
                            }
                        }
                        AnnotateCmd::Clear => {
                            if let Ok(mut s) = state.lock() {
                                s.items.clear();
                            }
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            visible = false;
                        }
                    }
                }

                if dirty {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                std::thread::sleep(Duration::from_millis(16));
            }

            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
        }
    }

    unsafe extern "system" fn annotate_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TIMER {
            return LRESULT(0);
        }
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let black = CreateSolidBrush(COLORREF(0x00000000));
            let _ = FillRect(hdc, &ps.rcPaint, black);
            let _ = DeleteObject(HGDIOBJ(black.0));

            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Arc<Mutex<AnnotateState>>;
            if !ptr.is_null() {
                if let Ok(st) = (*ptr).lock() {
                    let ox = st.origin_x;
                    let oy = st.origin_y;
                    let font = CreateFontW(
                        18,
                        0,
                        0,
                        0,
                        FW_BOLD.0 as i32,
                        0,
                        0,
                        0,
                        windows::Win32::Graphics::Gdi::FONT_CHARSET(1),
                        FONT_OUTPUT_PRECISION(0),
                        FONT_CLIP_PRECISION(0),
                        FONT_QUALITY(5),
                        0,
                        PCWSTR::null(),
                    );
                    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
                    let _ = SetBkMode(hdc, TRANSPARENT);
                    let null_brush = GetStockObject(NULL_BRUSH);

                    for item in &st.items {
                        let color = rgb_to_colorref(item.color_rgb);
                        let pen = CreatePen(PS_SOLID, 3, color);
                        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
                        let old_brush = SelectObject(hdc, null_brush);

                        let (rx, ry, rw, rh) = item.rect;
                        let left = rx - ox;
                        let top = ry - oy;
                        let right = left + rw.max(12);
                        let bottom = top + rh.max(12);

                        match item.kind {
                            AnnotationKind::Box => {
                                let _ = Rectangle(hdc, left, top, right, bottom);
                            }
                            AnnotationKind::Circle => {
                                let _ = Ellipse(hdc, left, top, right, bottom);
                            }
                            AnnotationKind::Arrow => {
                                let (tx, ty) = item
                                    .to_point
                                    .map(|(x, y)| (x - ox, y - oy))
                                    .unwrap_or(((left + right) / 2, (top + bottom) / 2));
                                let _ = MoveToEx(hdc, left, top, None);
                                let _ = LineTo(hdc, tx, ty);
                                let _ = Ellipse(hdc, tx - 5, ty - 5, tx + 5, ty + 5);
                            }
                            AnnotationKind::Step => {
                                let badge_brush = CreateSolidBrush(color);
                                let prev_brush = SelectObject(hdc, HGDIOBJ(badge_brush.0));
                                let _ = Ellipse(hdc, left, top, left + 28, top + 28);
                                let _ = SelectObject(hdc, prev_brush);
                                let _ = DeleteObject(HGDIOBJ(badge_brush.0));
                                let num_str = item.step_number.unwrap_or(1).to_string();
                                let mut wide: Vec<u16> = num_str.encode_utf16().collect();
                                let mut rc = RECT {
                                    left,
                                    top,
                                    right: left + 28,
                                    bottom: top + 28,
                                };
                                let _ = SetTextColor(hdc, COLORREF(0x00FFFFFF));
                                let _ = DrawTextW(
                                    hdc,
                                    &mut wide,
                                    &mut rc,
                                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                                );
                            }
                            AnnotationKind::Card => {
                                let card_brush = CreateSolidBrush(COLORREF(0x00241E1A));
                                let prev_brush = SelectObject(hdc, HGDIOBJ(card_brush.0));
                                let _ = RoundRect(hdc, left, top, right, bottom, 10, 10);
                                let _ = SelectObject(hdc, prev_brush);
                                let _ = DeleteObject(HGDIOBJ(card_brush.0));
                            }
                        }

                        if !item.label.is_empty() && item.kind != AnnotationKind::Step {
                            let mut wide: Vec<u16> = item.label.encode_utf16().collect();
                            let mut rc = RECT {
                                left,
                                top: (top - 26).max(0),
                                right: (left + 260).max(right),
                                bottom: top.max(24),
                            };
                            let _ = SetTextColor(hdc, color);
                            let _ = DrawTextW(
                                hdc,
                                &mut wide,
                                &mut rc,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                            );
                        }

                        let _ = SelectObject(hdc, old_brush);
                        let _ = SelectObject(hdc, old_pen);
                        let _ = DeleteObject(HGDIOBJ(pen.0));
                    }

                    let _ = SelectObject(hdc, old_font);
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }

            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        if msg == WM_CLOSE {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        if msg == WM_DESTROY {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Arc<Mutex<AnnotateState>>;
            if !ptr.is_null() {
                let _ = Box::from_raw(ptr);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_kind_parser_and_security_guards() {
        assert_eq!(parse_annotation_kind("box"), Some(AnnotationKind::Box));
        assert_eq!(
            parse_annotation_kind("Circle"),
            Some(AnnotationKind::Circle)
        );
        assert_eq!(parse_annotation_kind("arrow"), Some(AnnotationKind::Arrow));
        assert_eq!(parse_annotation_kind("step"), Some(AnnotationKind::Step));
        assert_eq!(parse_annotation_kind("card"), Some(AnnotationKind::Card));
        assert_eq!(parse_annotation_kind("unknown"), None);

        // Password fields and credential managers must be strictly blocked.
        assert!(validate_annotation_target(true, "Notepad").is_err());
        assert!(validate_annotation_target(false, "KeePassXC - Vault").is_err());
        assert!(validate_annotation_target(false, "1Password").is_err());
        assert!(validate_annotation_target(false, "EPLAN Electric P8").is_ok());
    }

    #[test]
    fn draw_and_clear_annotations_roundtrip() {
        clear_annotations();
        assert_eq!(active_annotation_count(), 0);
        let items = vec![
            AnnotationItem {
                kind: AnnotationKind::Box,
                rect: (100, 200, 120, 40),
                to_point: None,
                label: "Click Save".into(),
                step_number: None,
                color_rgb: 0x10B981,
            },
            AnnotationItem {
                kind: AnnotationKind::Step,
                rect: (80, 190, 28, 28),
                to_point: None,
                label: String::new(),
                step_number: Some(1),
                color_rgb: 0x10B981,
            },
        ];
        assert_eq!(draw_annotations(items).unwrap(), 2);
        assert_eq!(active_annotation_count(), 2);
        clear_annotations();
        assert_eq!(active_annotation_count(), 0);
    }
}
