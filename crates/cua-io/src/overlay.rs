//! Interactive desktop control bar for supervision mode.
//!
//! The bar replaces the old passive click-through capsule. It is a small
//! always-on-top pill that the operator can actually interact with:
//!
//! 1. **Buttons**: ⏻ turns supervision off (pure background: the bar hides
//!    and the takeover hooks stand down); ✕ gracefully ends the process —
//!    the runner finishes its current step, writes the audit trail and exits.
//! 2. **Drag**: the blank area acts as a caption bar — drag anywhere outside
//!    the buttons to move; the position persists across restarts.
//! 3. **Capture immunity**: `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`
//!    still keeps the bar out of every screenshot, so vision models never see
//!    it and never click "through" it by accident — while it stays clickable
//!    for humans; capture exclusion and interactivity do not conflict.
//! 4. **Action transparency**: while the agent is executing an input action
//!    the bar temporarily re-enables `WS_EX_TRANSPARENT`, so an injected
//!    click aimed at a target under the bar lands on the real target. The
//!    moment the action finishes the bar becomes interactive again.
//! 5. **Not bound to one task**: the bar is a process-level singleton — in
//!    serve mode it persists across tasks and shows a standby state between
//!    them; `Ctrl+Alt+O` shows/hides it at any time.
//!
//! Non-Windows platforms get a no-op implementation with the same API.

#[cfg(windows)]
pub use imp::WindowsBar;

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::spawn;
    use std::time::Duration;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, MoveToEx,
        RoundRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_LEFT, DT_NOPREFIX,
        DT_SINGLELINE, DT_VCENTER, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY,
        FW_BOLD, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, PS_SOLID, SRCCOPY,
        TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
        GetWindowLongPtrW, GetWindowRect, KillTimer, PeekMessageW, PostQuitMessage,
        RegisterClassExW, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity,
        SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
        GWL_EXSTYLE, HTCAPTION, HTCLIENT, LWA_ALPHA, LWA_COLORKEY, PM_REMOVE, SM_CXSCREEN,
        SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WM_DESTROY,
        WM_EXITSIZEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_PAINT,
        WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    pub const BAR_WIDTH: i32 = 608;
    pub const BAR_HEIGHT: i32 = 50;

    /// The `[● 录制]` / `[■ 停止]` human demonstration recorder button rect, in client coordinates.
    pub fn record_rect() -> RECT {
        RECT {
            left: BAR_WIDTH - 284,
            top: 8,
            right: BAR_WIDTH - 214,
            bottom: 42,
        }
    }

    /// The `切人工` / `交还AI` control-lease switch rect (action-labelled), in client coordinates.
    pub fn control_rect() -> RECT {
        RECT {
            left: BAR_WIDTH - 208,
            top: 8,
            right: BAR_WIDTH - 138,
            bottom: 42,
        }
    }

    /// The `[教学]` / `[极速]` smooth-cursor & visual-halo toggle rect, in client coordinates.
    pub fn teach_rect() -> RECT {
        RECT {
            left: BAR_WIDTH - 132,
            top: 8,
            right: BAR_WIDTH - 82,
            bottom: 42,
        }
    }

    /// The ⏻ (supervision on/off) button rect, in client coordinates.
    pub fn power_rect() -> RECT {
        RECT {
            left: BAR_WIDTH - 76,
            top: 8,
            right: BAR_WIDTH - 44,
            bottom: 42,
        }
    }

    /// The ✕ (graceful end) button rect, in client coordinates.
    pub fn close_rect() -> RECT {
        RECT {
            left: BAR_WIDTH - 40,
            top: 8,
            right: BAR_WIDTH - 8,
            bottom: 42,
        }
    }

    pub fn rect_contains(r: &RECT, x: i32, y: i32) -> bool {
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }

    /// Which interactive zone a client point falls into. Pure, testable.
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum Zone {
        RecordToggle,
        ControlToggle,
        TeachToggle,
        Power,
        Close,
        /// Blank area: drag handle (OS caption semantics).
        Drag,
    }

    pub fn zone_at(x: i32, y: i32) -> Zone {
        if rect_contains(&record_rect(), x, y) {
            Zone::RecordToggle
        } else if rect_contains(&control_rect(), x, y) {
            Zone::ControlToggle
        } else if rect_contains(&teach_rect(), x, y) {
            Zone::TeachToggle
        } else if rect_contains(&power_rect(), x, y) {
            Zone::Power
        } else if rect_contains(&close_rect(), x, y) {
            Zone::Close
        } else {
            Zone::Drag
        }
    }

    /// Unpacks packed signed shorts from an lParam (negative on multi-monitor).
    pub fn point_from_lparam(lparam: LPARAM) -> POINT {
        POINT {
            x: (lparam.0 & 0xFFFF) as u16 as i16 as i32,
            y: ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
        }
    }

    /// WM_LBUTTONDOWN / WM_LBUTTONUP `lParam` ALREADY carries CLIENT coordinates
    /// (unlike WM_NCHITTEST whose `lParam` is screen coordinates). Never apply
    /// screen_to_client on button mouse messages, or non-zero window origins
    /// double-offset every click into negative client coords (Zone::Drag).
    pub fn client_click_point_from_lparam(lparam: LPARAM) -> POINT {
        point_from_lparam(lparam)
    }

    /// Converts a screen point to this window's client coordinates. The bar is
    /// a borderless `WS_POPUP`, so the client origin equals the window origin.
    unsafe fn screen_to_client(hwnd: HWND, pt: &mut POINT) {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            pt.x -= rect.left;
            pt.y -= rect.top;
        }
    }

    #[derive(Clone, Debug)]
    struct State {
        step: usize,
        max_steps: usize,
        status: String,
        /// True between tasks: the bar shows its standby face.
        idle: bool,
        breath: u8,
        breath_dir: bool,
        takeover: Arc<crate::takeover::TakeoverState>,
    }

    /// Visual mode derived from the takeover state each paint tick.
    #[derive(Clone, Copy, PartialEq)]
    enum RunMode {
        /// Agent in control — green, breathing dot.
        Running,
        /// Human has seized the keyboard/mouse — amber, agent is parked.
        Paused,
        /// Task stopped outright — red, runner is winding down.
        Stopped,
    }

    impl RunMode {
        fn from_status(status: u8) -> Self {
            match status {
                crate::takeover::PAUSED => RunMode::Paused,
                crate::takeover::STOPPED => RunMode::Stopped,
                _ => RunMode::Running,
            }
        }

        /// Accent color (BGR) for the border, dot and status text.
        fn accent(&self) -> COLORREF {
            match self {
                // emerald  RGB(0,220,150)   -> BGR 0x0096DC00
                RunMode::Running => COLORREF(0x0096DC00),
                // amber    RGB(255,176,0)   -> BGR 0x0000B0FF
                RunMode::Paused => COLORREF(0x0000B0FF),
                // red      RGB(255,80,80)   -> BGR 0x005050FF
                RunMode::Stopped => COLORREF(0x005050FF),
            }
        }

        /// Status-line text shown when the agent is not the one in control.
        #[allow(dead_code)]
        fn status_text(&self) -> &'static str {
            match self {
                // Empty means "let the runner's status show through".
                RunMode::Running => "",
                RunMode::Paused => "人工接管中 · agent 已暂停",
                RunMode::Stopped => "已停止 · 正在恢复现场",
            }
        }
    }

    enum Command {
        Update {
            step: usize,
            max_steps: usize,
            status: String,
        },
        /// A new supervised task attached to the bar.
        Begin { task: String, max_steps: usize },
        /// Task over: show the standby face (the bar outlives the task).
        Idle(String),
        /// Trigger immediate repaint after owner/mode switch.
        Refresh,
    }

    pub struct WindowsBar {
        tx: Sender<Command>,
        alive: Arc<AtomicBool>,
    }

    impl WindowsBar {
        pub fn start(
            task: &str,
            max_steps: usize,
            takeover: Arc<crate::takeover::TakeoverState>,
            visible: Arc<AtomicBool>,
            action: Arc<AtomicBool>,
        ) -> Option<Self> {
            let (tx, rx) = channel::<Command>();
            let alive = Arc::new(AtomicBool::new(true));
            let alive_clone = alive.clone();

            let initial_status = if task.is_empty() {
                "待机就绪 · Ctrl+Alt+M 切权".to_string()
            } else {
                task.chars().take(28).collect::<String>()
            };
            // An empty task hint means the bar was mounted process-wide
            // (serve --supervise) rather than for a specific run: start in
            // standby instead of showing "Step 1/0".
            let start_idle = task.is_empty();

            let (init_tx, init_rx) = channel::<bool>();

            // The bar thread lives for the process (the hub is a singleton);
            // detaching the handle is deliberate — there is no join path.
            spawn(move || {
                run_bar_loop(
                    rx,
                    init_tx,
                    alive_clone,
                    initial_status,
                    start_idle,
                    max_steps,
                    takeover,
                    visible,
                    action,
                );
            });

            match init_rx.recv_timeout(Duration::from_millis(800)) {
                Ok(true) => Some(Self { tx, alive }),
                _ => None,
            }
        }

        pub fn update(&self, step: usize, max_steps: usize, status: &str) {
            if self.alive.load(Ordering::SeqCst) {
                let _ = self.tx.send(Command::Update {
                    step,
                    max_steps,
                    status: status.chars().take(35).collect(),
                });
            }
        }

        pub fn begin_task(&self, task: &str, max_steps: usize) {
            if self.alive.load(Ordering::SeqCst) {
                let _ = self.tx.send(Command::Begin {
                    task: task.chars().take(28).collect(),
                    max_steps,
                });
            }
        }

        pub fn end_task(&self, summary: &str) {
            if self.alive.load(Ordering::SeqCst) {
                let _ = self
                    .tx
                    .send(Command::Idle(summary.chars().take(35).collect()));
            }
        }

        pub fn refresh(&self) {
            if self.alive.load(Ordering::Relaxed) {
                let _ = self.tx.send(Command::Refresh);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_bar_loop(
        rx: Receiver<Command>,
        init_tx: Sender<bool>,
        alive: Arc<AtomicBool>,
        initial_status: String,
        start_idle: bool,
        max_steps: usize,
        takeover: Arc<crate::takeover::TakeoverState>,
        visible: Arc<AtomicBool>,
        action: Arc<AtomicBool>,
    ) {
        let state = Arc::new(Mutex::new(State {
            step: 0,
            max_steps,
            status: initial_status,
            idle: start_idle,
            breath: 0,
            breath_dir: true,
            takeover,
        }));

        unsafe {
            let class_name: Vec<u16> = "CUA_Supervise_Bar\0".encode_utf16().collect();
            let wnd_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(bar_wnd_proc),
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

            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            // Restore the persisted position (dragged last run) or default to
            // top-centre; either way keep the whole bar on screen.
            let (left, top) = crate::supervise::load_saved_position()
                .map(|(x, y)| {
                    crate::supervise::clamp_position(
                        x, y, BAR_WIDTH, BAR_HEIGHT, screen_w, screen_h,
                    )
                })
                .unwrap_or_else(|| (((screen_w - BAR_WIDTH) / 2).max(10), 14));
            // Never stack multiple processes' bars on the exact same pixels: offset to a free slot.
            let (left, top) = offset_from_existing_bars(left, top, screen_w, screen_h);

            // Interactive: no WS_EX_TRANSPARENT here — the bit is toggled
            // dynamically while the agent executes an input action. NOACTIVATE
            // keeps button clicks from stealing keyboard focus.
            let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

            let hwnd = match CreateWindowExW(
                ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(
                    "CUA_Supervise_Bar\0"
                        .encode_utf16()
                        .collect::<Vec<_>>()
                        .as_ptr(),
                ),
                WS_POPUP,
                left,
                top,
                BAR_WIDTH,
                BAR_HEIGHT,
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

            // 1. Transparent colorkey 0x000000 (black pixels are completely see-through)
            // 2. Alpha 238 (~93% opacity for the bar body)
            let _ = SetLayeredWindowAttributes(
                hwnd,
                COLORREF(0x00000000),
                238,
                LWA_COLORKEY | LWA_ALPHA,
            );

            // Exclude from all desktop captures (DWM hardware-level isolation):
            // humans see and click the bar, models receive a clean screenshot.
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let state_raw = Box::into_raw(Box::new(state.clone()));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw as isize);

            // Smooth breath animation timer (70ms)
            let _ = SetTimer(Some(hwnd), 1, 70, None);

            // InputOnly hubs start with `visible == false`: never flash the
            // legacy bar before the loop's first visibility transition.
            let initially_visible = visible.load(Ordering::Relaxed);
            if initially_visible {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            crate::supervise::update_bar_bounds(left, top, left + BAR_WIDTH, top + BAR_HEIGHT);
            let _ = init_tx.send(true);

            let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            let mut last_shown = initially_visible;
            let mut last_transparent = false;
            'event_loop: loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_CLOSE || msg.message == WM_DESTROY {
                        break 'event_loop;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                // Commands from the runner thread.
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Command::Update {
                            step,
                            max_steps,
                            status,
                        } => {
                            if let Ok(mut s) = state.lock() {
                                s.step = step;
                                s.max_steps = max_steps;
                                s.status = status;
                                s.idle = false;
                            }
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(hwnd),
                                None,
                                false,
                            );
                        }
                        Command::Begin { task, max_steps } => {
                            if let Ok(mut s) = state.lock() {
                                s.max_steps = max_steps;
                                s.status = if task.is_empty() {
                                    "监督待机中".to_string()
                                } else {
                                    task
                                };
                                s.idle = false;
                                s.step = 0;
                            }
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(hwnd),
                                None,
                                false,
                            );
                        }
                        Command::Idle(summary) => {
                            if let Ok(mut s) = state.lock() {
                                s.status = summary;
                                s.idle = true;
                            }
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(hwnd),
                                None,
                                false,
                            );
                        }
                        Command::Refresh => {
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(hwnd),
                                None,
                                false,
                            );
                        }
                    }
                }

                // Show/hide transitions (⏻ off, Ctrl+Alt+O, end-of-run hide).
                let shown = visible.load(Ordering::Relaxed);
                if shown != last_shown {
                    let _ = ShowWindow(hwnd, if shown { SW_SHOWNOACTIVATE } else { SW_HIDE });
                    last_shown = shown;
                }

                // Click-through while the agent executes an input action, so
                // injected clicks aimed under the bar land on the real target.
                let transparent = action.load(Ordering::Relaxed);
                if transparent != last_transparent {
                    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as i32;
                    let ex = if transparent {
                        ex | WS_EX_TRANSPARENT.0 as i32
                    } else {
                        ex & !(WS_EX_TRANSPARENT.0 as i32)
                    };
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
                    last_transparent = transparent;
                }

                std::thread::sleep(Duration::from_millis(16));
            }

            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            alive.store(false, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn enum_bars_cb(
        hwnd: windows::Win32::Foundation::HWND,
        lparam: LPARAM,
    ) -> windows::core::BOOL {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsWindowVisible};
            let out = &mut *(lparam.0 as *mut Vec<(i32, i32, i32, i32)>);
            if IsWindowVisible(hwnd).as_bool() {
                let mut cls = [0u16; 64];
                let n = GetClassNameW(hwnd, &mut cls);
                let s = String::from_utf16_lossy(&cls[..n as usize]);
                if s == "CUA_Supervise_Bar" {
                    let mut r = RECT::default();
                    if GetWindowRect(hwnd, &mut r).is_ok() {
                        out.push((r.left, r.top, r.right, r.bottom));
                    }
                }
            }
            windows::core::BOOL(1)
        }
    }

    fn offset_from_existing_bars(left: i32, top: i32, screen_w: i32, screen_h: i32) -> (i32, i32) {
        use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
        let mut occupied: Vec<(i32, i32, i32, i32)> = Vec::new();
        unsafe {
            let _ = EnumWindows(
                Some(enum_bars_cb),
                LPARAM((&mut occupied as *mut Vec<(i32, i32, i32, i32)>) as isize),
            );
        }
        crate::overlay::pick_non_overlapping_bar_pos(
            (left, top),
            BAR_WIDTH,
            BAR_HEIGHT,
            screen_w,
            screen_h,
            &occupied,
        )
    }

    static CAPTION_DOWN_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    static CAPTION_DOWN_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    static CAPTION_DOWN_VALID: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    unsafe extern "system" fn bar_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Arc<Mutex<State>>;

        match msg {
            WM_NCHITTEST => {
                // Buttons are clickable (HTCLIENT); the rest of the bar is the
                // drag handle (HTCAPTION → OS drag + WM_EXITSIZEMOVE on drop).
                let mut pt = point_from_lparam(lparam);
                screen_to_client(hwnd, &mut pt);
                match zone_at(pt.x, pt.y) {
                    Zone::Drag => LRESULT(HTCAPTION as isize),
                    _ => LRESULT(HTCLIENT as isize),
                }
            }
            WM_LBUTTONDOWN => {
                let pt = client_click_point_from_lparam(lparam);
                match zone_at(pt.x, pt.y) {
                    Zone::RecordToggle => {
                        let _ = crate::supervise::toggle_recording();
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                    // ControlToggle intentionally acts on WM_LBUTTONUP (clean press+release click),
                    // so press-down visuals never race with global mouse hooks.
                    Zone::ControlToggle => {}
                    Zone::TeachToggle => {
                        let _ = crate::supervise::toggle_teach_mode();
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                    Zone::Power => crate::supervise::turn_off(),
                    Zone::Close => crate::supervise::request_quit(),
                    Zone::Drag => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let pt = client_click_point_from_lparam(lparam);
                if zone_at(pt.x, pt.y) == Zone::ControlToggle {
                    crate::supervise::toggle_control_owner();
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDOWN => {
                if wparam.0 == HTCAPTION as usize {
                    let mut p = POINT { x: 0, y: 0 };
                    if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p).is_ok() {
                        CAPTION_DOWN_X.store(p.x, std::sync::atomic::Ordering::Relaxed);
                        CAPTION_DOWN_Y.store(p.y, std::sync::atomic::Ordering::Relaxed);
                        CAPTION_DOWN_VALID.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_EXITSIZEMOVE => {
                // Click (press+release without dragging >4px) on bar body/status text = toggle owner.
                // Real drag (>4px movement) moves the bar as usual.
                let mut moved_from_down = false;
                if CAPTION_DOWN_VALID.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    let dx0 = CAPTION_DOWN_X.load(std::sync::atomic::Ordering::Relaxed);
                    let dy0 = CAPTION_DOWN_Y.load(std::sync::atomic::Ordering::Relaxed);
                    let mut p = POINT { x: 0, y: 0 };
                    if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p).is_ok() {
                        let d = (p.x - dx0).abs() + (p.y - dy0).abs();
                        moved_from_down = d > 4;
                    }
                }
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    crate::supervise::update_bar_bounds(
                        rect.left,
                        rect.top,
                        rect.right,
                        rect.bottom,
                    );
                    crate::supervise::persist_position(rect.left, rect.top);
                }
                if !moved_from_down {
                    crate::supervise::toggle_control_owner();
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if !ptr.is_null() {
                    let arc = &*ptr;
                    if let Ok(mut s) = arc.lock() {
                        if s.breath_dir {
                            s.breath = s.breath.saturating_add(6);
                            if s.breath >= 180 {
                                s.breath_dir = false;
                            }
                        } else {
                            s.breath = s.breath.saturating_sub(6);
                            if s.breath <= 10 {
                                s.breath_dir = true;
                            }
                        }
                    }
                    // Pull cross-process lease changes (other bar, hotkey, MCP human tool)
                    // before repainting so every bar shows the same live owner.
                    crate::supervise::sync_global_from_prefs();
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                if !ptr.is_null() {
                    let arc = &*ptr;
                    let (step, max_steps, status, breath, mode, idle, manual_hold) =
                        if let Ok(s) = arc.lock() {
                            let mode = RunMode::from_status(s.takeover.status());
                            (
                                s.step,
                                s.max_steps,
                                s.status.clone(),
                                s.breath,
                                mode,
                                s.idle,
                                s.takeover.is_manual_hold(),
                            )
                        } else {
                            (0, 0, String::new(), 0, RunMode::Running, false, false)
                        };

                    let prefs = crate::control::current_prefs();
                    let teach_on = prefs.motion == crate::control::PointerMotion::Smooth
                        && prefs.visual_cursor;
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.0.is_null() {
                        draw_bar(
                            hdc,
                            step,
                            max_steps,
                            &status,
                            breath,
                            mode,
                            idle,
                            manual_hold,
                            teach_on,
                        );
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

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_bar(
        hdc: HDC,
        step: usize,
        max_steps: usize,
        status: &str,
        breath: u8,
        mode: RunMode,
        idle: bool,
        manual_hold: bool,
        teach_on: bool,
    ) {
        // Double-buffering in memory DC to guarantee flicker-free rendering
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let mem_bmp = CreateCompatibleBitmap(hdc, BAR_WIDTH, BAR_HEIGHT);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

        // 1. Fill entire window with black (0x000000), which SetLayeredWindowAttributes
        // treats as completely transparent / hollow.
        let black_brush = CreateSolidBrush(COLORREF(0x00000000));
        let full_rect = RECT {
            left: 0,
            top: 0,
            right: BAR_WIDTH,
            bottom: BAR_HEIGHT,
        };
        FillRect(mem_dc, &full_rect, black_brush);
        let _ = DeleteObject(HGDIOBJ(black_brush.0));

        // 2. Dark pill body with a mode-colored border (ruby-red when recording).
        let recording = crate::recorder::is_recording();
        let rec_steps = crate::recorder::live_step_count();
        let effective_accent = if recording {
            COLORREF(0x005050FF) // Ruby red BGR
        } else {
            mode.accent()
        };
        let bg_brush = CreateSolidBrush(COLORREF(0x001E1816)); // BGR: R=22, G=24, B=30
        let border_pen = CreatePen(PS_SOLID, 1, effective_accent);
        let old_brush = SelectObject(mem_dc, HGDIOBJ(bg_brush.0));
        let old_pen = SelectObject(mem_dc, HGDIOBJ(border_pen.0));

        let _ = RoundRect(mem_dc, 2, 2, BAR_WIDTH - 2, BAR_HEIGHT - 2, 24, 24);

        SelectObject(mem_dc, old_brush);
        SelectObject(mem_dc, old_pen);
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        let _ = DeleteObject(HGDIOBJ(border_pen.0));

        // 3. Status dot in the accent color; running or recording breathes, others hold.
        let accent = effective_accent.0; // 0x00BBGGRR
        let base_g = (accent >> 8) & 0xFF;
        let base_r = accent & 0xFF;
        let pulse = if recording || (mode == RunMode::Running && !idle) {
            breath as u32
        } else {
            0
        };
        let g_val = (base_g + pulse).min(255);
        let r_val = (base_r + pulse / 4).min(255);
        let dot_color = COLORREF((g_val << 8) | r_val);
        let dot_brush = CreateSolidBrush(dot_color);
        let null_pen = CreatePen(PS_SOLID, 0, dot_color);
        let old_b = SelectObject(mem_dc, HGDIOBJ(dot_brush.0));
        let old_p = SelectObject(mem_dc, HGDIOBJ(null_pen.0));

        let _ = windows::Win32::Graphics::Gdi::Ellipse(mem_dc, 16, 18, 28, 30);

        SelectObject(mem_dc, old_b);
        SelectObject(mem_dc, old_p);
        let _ = DeleteObject(HGDIOBJ(dot_brush.0));
        let _ = DeleteObject(HGDIOBJ(null_pen.0));

        // 4. Texts: title and status line.
        SetBkMode(mem_dc, TRANSPARENT);

        let font_title = create_gdi_font(12, FW_BOLD);
        SelectObject(mem_dc, HGDIOBJ(font_title.0));
        SetTextColor(mem_dc, COLORREF(0x00FFFFFF)); // White

        let title_text: Vec<u16> = if recording {
            format!("● CUA-HUB 演示录制中 · {rec_steps} 步")
        } else {
            match mode {
                RunMode::Paused if manual_hold => "CUA-HUB 人工操控 · AI 已锁定".to_string(),
                RunMode::Paused => {
                    if max_steps > 0 {
                        format!("CUA-HUB 人工接管 · Step {step}/{max_steps}")
                    } else {
                        "CUA-HUB 人工接管中".to_string()
                    }
                }
                RunMode::Stopped => "CUA-HUB 已停止".to_string(),
                RunMode::Running if idle => "CUA-HUB 待机 · AI 就绪".to_string(),
                RunMode::Running if max_steps > 0 => {
                    format!("CUA-HUB AI 操控中 · Step {step}/{max_steps}")
                }
                RunMode::Running => "CUA-HUB AI 操控中".to_string(),
            }
        }
        .encode_utf16()
        .collect();
        let mut title_rect = RECT {
            left: 38,
            top: 8,
            right: record_rect().left - 8,
            bottom: 24,
        };
        DrawTextW(
            mem_dc,
            &mut title_text.clone(),
            &mut title_rect,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER,
        );

        let font_sub = create_gdi_font(10, FW_NORMAL);
        SelectObject(mem_dc, HGDIOBJ(font_sub.0));
        SetTextColor(mem_dc, effective_accent);

        let status_str = if recording {
            "点右侧 [■ 停止] 或按 Ctrl+Alt+R 生成微技能"
        } else {
            match mode {
                RunMode::Paused if manual_hold => "人工锁定 · 点 [交还AI] 或 Ctrl+Alt+M 切回",
                RunMode::Paused => "人工暂停 · 点 [交还AI] 或 Ctrl+Alt+M 切回",
                RunMode::Stopped => "已停止 · 点 [交还AI] 或 Ctrl+Alt+M 恢复",
                RunMode::Running => {
                    if idle {
                        "AI 待机 · 点 [切人工] 或 Ctrl+Alt+M"
                    } else if status.is_empty() {
                        "AI 执行中 · 动鼠标或按 Ctrl+Alt+M 切人工"
                    } else {
                        status
                    }
                }
            }
        };
        let mut sub_text: Vec<u16> = status_str.encode_utf16().collect();
        let mut sub_rect = RECT {
            left: 38,
            top: 26,
            right: record_rect().left - 8,
            bottom: 42,
        };
        DrawTextW(
            mem_dc,
            &mut sub_text,
            &mut sub_rect,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER,
        );

        // 5. Interactive buttons: Record toggle, Control lease switch, Teach toggle, Power, Close.
        let font_btn = create_gdi_font(11, FW_BOLD);
        SelectObject(mem_dc, HGDIOBJ(font_btn.0));

        let (rec_bg, rec_border, rec_fg, rec_label) = if recording {
            (
                COLORREF(0x001E1A42),
                COLORREF(0x005050FF),
                COLORREF(0x00A0A0FF),
                "■ 停止",
            )
        } else {
            (
                COLORREF(0x0024222A),
                COLORREF(0x00605A78),
                COLORREF(0x00C8C0E8),
                "● 录制",
            )
        };
        draw_pill_button(mem_dc, record_rect(), rec_bg, rec_border, rec_fg, rec_label);

        let (ctrl_bg, ctrl_border, ctrl_fg, ctrl_label) =
            if mode == RunMode::Running && !manual_hold {
                (
                    COLORREF(0x00243022),
                    COLORREF(0x0096DC00),
                    COLORREF(0x00B8FF80),
                    "切人工",
                )
            } else {
                (
                    COLORREF(0x0010283A),
                    COLORREF(0x0000B0FF),
                    COLORREF(0x0040D0FF),
                    "交还AI",
                )
            };
        draw_pill_button(
            mem_dc,
            control_rect(),
            ctrl_bg,
            ctrl_border,
            ctrl_fg,
            ctrl_label,
        );

        let (teach_bg, teach_border, teach_fg, teach_label) = if teach_on {
            (
                COLORREF(0x002E2A1A),
                COLORREF(0x00E0C800),
                COLORREF(0x00FFF080),
                "教学",
            )
        } else {
            (
                COLORREF(0x002A2624),
                COLORREF(0x00606870),
                COLORREF(0x00A0A8B0),
                "极速",
            )
        };
        draw_pill_button(
            mem_dc,
            teach_rect(),
            teach_bg,
            teach_border,
            teach_fg,
            teach_label,
        );

        draw_button_chrome(mem_dc, power_rect());
        draw_power_icon(mem_dc, power_rect());
        draw_button_chrome(mem_dc, close_rect());
        draw_close_icon(mem_dc, close_rect());

        // Blit back to target DC
        let _ = BitBlt(
            hdc,
            0,
            0,
            BAR_WIDTH,
            BAR_HEIGHT,
            Some(mem_dc),
            0,
            0,
            SRCCOPY,
        );

        let _ = DeleteObject(HGDIOBJ(font_title.0));
        let _ = DeleteObject(HGDIOBJ(font_sub.0));
        let _ = DeleteObject(HGDIOBJ(font_btn.0));

        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
        let _ = DeleteDC(mem_dc);
    }

    unsafe fn draw_pill_button(
        hdc: HDC,
        mut rect: RECT,
        bg: COLORREF,
        border: COLORREF,
        fg: COLORREF,
        label: &str,
    ) {
        let body = CreateSolidBrush(bg);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_brush = SelectObject(hdc, HGDIOBJ(body.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, 10, 10);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(body.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));

        SetTextColor(hdc, fg);
        let mut text: Vec<u16> = label.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut text,
            &mut rect,
            DT_CENTER | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER,
        );
    }

    /// Raised button chrome: lighter body + grey border so both icons read
    /// against the dark pill.
    unsafe fn draw_button_chrome(hdc: HDC, rect: RECT) {
        let body = CreateSolidBrush(COLORREF(0x00302C28)); // BGR: R=40, G=44, B=48
        let pen = CreatePen(PS_SOLID, 1, COLORREF(0x005A6A78)); // grey-blue border
        let old_brush = SelectObject(hdc, HGDIOBJ(body.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, 10, 10);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(body.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }

    /// Power icon: circle outline with a vertical stem through the top.
    unsafe fn draw_power_icon(hdc: HDC, rect: RECT) {
        let white = COLORREF(0x00FFFFFF);
        let pen = CreatePen(PS_SOLID, 2, white);
        let null_brush = get_stock_null_brush();
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let old_brush = SelectObject(hdc, HGDIOBJ(null_brush.0));

        // Circle body, inset to leave room for the stem.
        let _ = windows::Win32::Graphics::Gdi::Ellipse(
            hdc,
            rect.left + 6,
            rect.top + 9,
            rect.right - 6,
            rect.bottom - 4,
        );
        // Vertical stem.
        let cx = (rect.left + rect.right) / 2;
        let _ = MoveToEx(hdc, cx, rect.top + 4, None);
        let _ = windows::Win32::Graphics::Gdi::LineTo(hdc, cx, (rect.top + rect.bottom) / 2 + 2);

        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }

    /// Close icon: a bold ✕.
    unsafe fn draw_close_icon(hdc: HDC, rect: RECT) {
        let white = COLORREF(0x00FFFFFF);
        let pen = CreatePen(PS_SOLID, 2, white);
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));

        let _ = MoveToEx(hdc, rect.left + 11, rect.top + 10, None);
        let _ = windows::Win32::Graphics::Gdi::LineTo(hdc, rect.right - 11, rect.bottom - 10);
        let _ = MoveToEx(hdc, rect.right - 11, rect.top + 10, None);
        let _ = windows::Win32::Graphics::Gdi::LineTo(hdc, rect.left + 11, rect.bottom - 10);

        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }

    // NULL_BRUSH stock object for outline-only icon shapes.
    unsafe fn get_stock_null_brush() -> windows::Win32::Graphics::Gdi::HBRUSH {
        windows::Win32::Graphics::Gdi::HBRUSH(
            windows::Win32::Graphics::Gdi::GetStockObject(
                windows::Win32::Graphics::Gdi::NULL_BRUSH,
            )
            .0,
        )
    }

    unsafe fn create_gdi_font(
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
            windows::Win32::Graphics::Gdi::FONT_CHARSET(1), // DEFAULT_CHARSET
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(2), // CLEARTYPE_QUALITY
            0,
            PCWSTR(font_name.as_ptr()),
        )
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::imp::{
        close_rect, control_rect, point_from_lparam, power_rect, record_rect, rect_contains,
        teach_rect, zone_at, Zone, BAR_HEIGHT, BAR_WIDTH,
    };

    #[test]
    fn buttons_live_inside_the_bar() {
        let rects = [
            record_rect(),
            control_rect(),
            teach_rect(),
            power_rect(),
            close_rect(),
        ];
        for r in rects {
            assert!(r.left >= 0 && r.right <= BAR_WIDTH, "button x within bar");
            assert!(r.top >= 0 && r.bottom <= BAR_HEIGHT, "button y within bar");
            assert!(
                r.left < r.right && r.top < r.bottom,
                "button rect non-empty"
            );
        }
        // Adjacent buttons must be strictly ordered and non-overlapping.
        for pair in rects.windows(2) {
            assert!(
                pair[0].right <= pair[1].left,
                "adjacent buttons must not overlap"
            );
        }
    }

    #[test]
    fn zone_hit_testing_routes_clicks() {
        let rec = record_rect();
        let ctrl = control_rect();
        let teach = teach_rect();
        let p = power_rect();
        let c = close_rect();
        assert_eq!(zone_at(rec.left + 2, rec.top + 2), Zone::RecordToggle);
        assert_eq!(zone_at(ctrl.left + 2, ctrl.top + 2), Zone::ControlToggle);
        assert_eq!(zone_at(teach.left + 2, teach.top + 2), Zone::TeachToggle);
        assert_eq!(zone_at(p.left + 2, p.top + 2), Zone::Power);
        assert_eq!(zone_at(c.left + 2, c.top + 2), Zone::Close);
        // Everything else is the drag handle.
        assert_eq!(zone_at(20, 20), Zone::Drag);
        assert_eq!(zone_at(200, 23), Zone::Drag);
        // Boundary: right-exclusive.
        assert_eq!(zone_at(ctrl.right, ctrl.top + 2), Zone::Drag);
        assert_eq!(zone_at(p.right, p.top + 2), Zone::Drag);
    }

    #[test]
    fn rect_contains_matches_zone_routing() {
        let c = close_rect();
        assert!(rect_contains(&c, c.left, c.top));
        assert!(!rect_contains(&c, c.right, c.top));
        assert!(!rect_contains(&c, c.left - 1, c.top));
    }

    #[test]
    fn packed_lparam_decodes_signed_screen_coords() {
        use windows::Win32::Foundation::LPARAM;
        // -1 encoded as unsigned 16-bit in both halves (multi-monitor edge).
        let lp = LPARAM(0xFFFF_FFFFu32 as isize);
        let pt = point_from_lparam(lp);
        assert_eq!((pt.x, pt.y), (-1, -1));
        let lp = LPARAM(((200u32) << 16 | 100u32) as isize);
        let pt = point_from_lparam(lp);
        assert_eq!((pt.x, pt.y), (100, 200));
    }
}

/// Axis-aligned rectangle overlap test in `(left, top, right, bottom)` coordinates.
#[cfg(any(windows, test))]
pub(crate) fn rects_overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
}

/// Picks an on-screen bar position that does not overlap any already-open control bar,
/// so multiple cua-hub processes never render stacked, ambiguous control bars on one spot.
#[cfg(any(windows, test))]
pub(crate) fn pick_non_overlapping_bar_pos(
    initial: (i32, i32),
    bar_w: i32,
    bar_h: i32,
    screen_w: i32,
    screen_h: i32,
    occupied: &[(i32, i32, i32, i32)],
) -> (i32, i32) {
    let clamp_c = |x: i32, y: i32| {
        let mx = (screen_w - bar_w).max(0);
        let my = (screen_h - bar_h).max(0);
        (x.clamp(0, mx), y.clamp(0, my))
    };
    let free = |pos: (i32, i32)| {
        let cand = (pos.0, pos.1, pos.0 + bar_w, pos.1 + bar_h);
        !occupied.iter().any(|b| rects_overlap(cand, *b))
    };
    let c0 = clamp_c(initial.0, initial.1);
    if free(c0) {
        return c0;
    }
    // Try stacked rows below initial position first, then next columns.
    for step in 1..24 {
        let row_try = clamp_c(c0.0, c0.1 + step * (bar_h + 8));
        if free(row_try) {
            return row_try;
        }
        let col_try = clamp_c(c0.0 - step * (bar_w + 12), c0.1);
        if free(col_try) {
            return col_try;
        }
    }
    c0
}

#[cfg(test)]
mod bar_layout_tests {
    #[test]
    fn non_overlapping_positions_offset_second_bar() {
        let occ = vec![(1050, 137, 1658, 187)];
        let pos =
            crate::overlay::pick_non_overlapping_bar_pos((1050, 137), 608, 50, 1920, 1080, &occ);
        assert_ne!(pos, (1050, 137));
        let rect = (pos.0, pos.1, pos.0 + 608, pos.1 + 50);
        assert!(
            !crate::overlay::rects_overlap(rect, occ[0]),
            "bars must not overlap"
        );
        assert!(pos.1 + 50 <= 1080 && pos.0 >= 0);

        // No occupied bars -> keeps requested position.
        assert_eq!(
            crate::overlay::pick_non_overlapping_bar_pos((1050, 137), 608, 50, 1920, 1080, &[]),
            (1050, 137)
        );
    }

    #[cfg(windows)]
    #[test]
    fn button_click_client_lparam_not_double_offset_by_window_screen_origin() {
        use windows::Win32::Foundation::LPARAM;
        // Bar at screen (1305, 80): real Windows WM_LBUTTONUP on control button center
        // carries CLIENT lParam (435, 25), NOT screen (1740, 105).
        let lp = LPARAM(435 | (25 << 16));
        let pt = super::imp::client_click_point_from_lparam(lp);
        assert_eq!((pt.x, pt.y), (435, 25));
        assert_eq!(
            super::imp::zone_at(pt.x, pt.y),
            super::imp::Zone::ControlToggle
        );

        // Also verify record button (x=360, y=25) does not alias control button.
        let lp_rec = LPARAM(360 | (25 << 16));
        let pt_rec = super::imp::client_click_point_from_lparam(lp_rec);
        assert_eq!(
            super::imp::zone_at(pt_rec.x, pt_rec.y),
            super::imp::Zone::RecordToggle
        );

        // Negative client x (left edge) sign-extends and stays Drag, never panics.
        let raw_lp: i64 = ((-5i16) as u16 as i64) | (20i64 << 16);
        let lp_neg = LPARAM(raw_lp as isize);
        let pt_neg = super::imp::client_click_point_from_lparam(lp_neg);
        assert_eq!((pt_neg.x, pt_neg.y), (-5, 20));
        assert_eq!(
            super::imp::zone_at(pt_neg.x, pt_neg.y),
            super::imp::Zone::Drag
        );
    }
}
