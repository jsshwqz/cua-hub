//! Input injection on top of `enigo`.

use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use cua_core::{Action, Error, MouseButton, Point, Result};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};

use crate::control::{
    self, plan_linear_drag_path, plan_pointer_path, ControlOwner, PointerMotion, RippleKind,
};

struct ActionVisualGuard;

impl Drop for ActionVisualGuard {
    fn drop(&mut self) {
        crate::supervise::notify_action_end();
    }
}

fn action_visual_meta(action: &Action, scale: f32) -> Option<(String, Option<(i32, i32)>)> {
    match action {
        Action::Move { to } => Some(("移动".to_string(), Some(phys(*to, scale)))),
        Action::Click { at, button, double } => {
            let label = if *double {
                "双击"
            } else {
                match button {
                    MouseButton::Left => "左键点击",
                    MouseButton::Right => "右键点击",
                    MouseButton::Middle => "中键点击",
                }
            };
            Some((label.to_string(), Some(phys(*at, scale))))
        }
        Action::Drag { from, .. } => Some(("拖拽".to_string(), Some(phys(*from, scale)))),
        Action::Type { .. } => Some(("输入文字".to_string(), None)),
        Action::Key { combo } => {
            let shown: String = combo.chars().take(14).collect();
            Some((format!("⌨ {shown}"), None))
        }
        Action::Scroll { at, .. } => Some(("滚动".to_string(), Some(phys(*at, scale)))),
        Action::Screenshot
        | Action::Zoom { .. }
        | Action::Wait { .. }
        | Action::Done { .. }
        | Action::Fail { .. }
        | Action::RunCommand { .. }
        | Action::InvokeElement { .. }
        | Action::SetElementValue { .. }
        | Action::CallUser { .. } => None,
    }
}

fn click_ripple_kind(button: MouseButton, double: bool) -> RippleKind {
    if double {
        RippleKind::DoubleClick
    } else {
        match button {
            MouseButton::Left => RippleKind::LeftClick,
            MouseButton::Right => RippleKind::RightClick,
            MouseButton::Middle => RippleKind::MiddleClick,
        }
    }
}

pub(crate) fn click_timings_ms(prefs: &control::ControlPreferences) -> (u64, u64) {
    if prefs.motion == PointerMotion::Smooth {
        (prefs.click_dwell_ms.max(25), 40)
    } else {
        (10, 12)
    }
}

fn move_mouse_animated<D: InputDevice + MousePosReader>(
    device: &mut D,
    x: i32,
    y: i32,
    linear: bool,
) -> Result<()> {
    let prefs = control::current_prefs();
    if prefs.motion == PointerMotion::Instant {
        device.send_move_mouse(x, y, Coordinate::Abs)?;
        crate::supervise::notify_cursor_step(x, y);
        return Ok(());
    }

    let from = device.current_location().unwrap_or((x, y));
    let path = if linear {
        plan_linear_drag_path(from, (x, y), prefs.glide_min_ms, prefs.glide_max_ms)
    } else {
        plan_pointer_path(from, (x, y), prefs.glide_min_ms, prefs.glide_max_ms)
    };

    let mut prev_sent = from;
    let total = path.points.len();
    for (idx, (px, py)) in path.points.into_iter().enumerate() {
        if crate::supervise::is_agent_interrupted() {
            return Err(Error::Input(
                "control_held_by_human: interrupted during pointer movement".into(),
            ));
        }
        if idx > 0 {
            if let Ok((cx, cy)) = device.current_location() {
                if (cx - prev_sent.0).abs() + (cy - prev_sent.1).abs() > 36 {
                    let _ = crate::supervise::set_owner(ControlOwner::Human);
                    return Err(Error::Input(
                        "control_held_by_human: physical mouse movement detected during glide"
                            .into(),
                    ));
                }
            }
        }
        device.send_move_mouse(px, py, Coordinate::Abs)?;
        crate::supervise::notify_cursor_step(px, py);
        prev_sent = (px, py);
        if path.step_delay_ms > 0 && idx + 1 < total {
            std::thread::sleep(Duration::from_millis(path.step_delay_ms));
        }
    }
    Ok(())
}

trait MousePosReader {
    fn current_location(&self) -> Result<(i32, i32)>;
}

impl MousePosReader for Enigo {
    fn current_location(&self) -> Result<(i32, i32)> {
        self.location().map_err(input_err)
    }
}

/// One process-wide Enigo instance so held buttons/keys survive across calls
/// (`mouse_down` → later `mouse_up`), which a per-call instance cannot do.
fn enigo() -> Result<MutexGuard<'static, Enigo>> {
    static INSTANCE: OnceLock<Mutex<Enigo>> = OnceLock::new();
    if INSTANCE.get().is_none() {
        let created = Enigo::new(&Settings::default())
            .map_err(|e| Error::Input(format!("enigo init: {e}")))?;
        let _ = INSTANCE.set(Mutex::new(created));
    }
    let m = INSTANCE.get().expect("just initialised");
    m.lock().or_else(|p| Ok(p.into_inner()))
}

/// Execute a mutating action. Points are in model space and are scaled by
/// `scale` (physical = model * scale).
pub fn apply(action: &Action, scale: f32) -> Result<()> {
    let Some((label, target)) = action_visual_meta(action, scale) else {
        return Ok(());
    };

    let _sup = crate::supervise::ensure_for_input();
    crate::supervise::check_agent_control()?;
    crate::supervise::notify_action_start(&label, target);
    let _visual_guard = ActionVisualGuard;

    let mut enigo = enigo()?;

    match action {
        Action::Move { to } => {
            let (x, y) = phys(*to, scale);
            move_mouse_animated(&mut *enigo, x, y, false)?;
        }
        Action::Click { at, button, double } => {
            let (x, y) = phys(*at, scale);
            move_mouse_animated(&mut *enigo, x, y, false)?;
            // Win32/Qt hit-testing can act on the pointer position from the
            // previous event when the button arrives in the same tick, which
            // shows up as "the click landed where the cursor used to be". Give
            // the move a frame (or teach dwell) before pressing.
            let prefs = control::current_prefs();
            let (dwell, hold) = click_timings_ms(&prefs);
            std::thread::sleep(Duration::from_millis(dwell));
            crate::supervise::check_agent_control()?;
            crate::supervise::notify_click_ripple(
                x,
                y,
                click_ripple_kind(*button, *double),
                &label,
            );
            let btn = map_button(*button);
            if *double {
                press_release(&mut enigo, btn, hold)?;
                std::thread::sleep(Duration::from_millis(
                    if prefs.motion == PointerMotion::Instant {
                        25
                    } else {
                        60
                    },
                ));
            }
            press_release(&mut enigo, btn, hold)?;
        }
        Action::Drag { from, to } => {
            let (x1, y1) = phys(*from, scale);
            let (x2, y2) = phys(*to, scale);
            move_mouse_animated(&mut *enigo, x1, y1, false)?;
            crate::supervise::check_agent_control()?;
            crate::supervise::notify_click_ripple(x1, y1, RippleKind::Drag, &label);
            let mut guard = InputGuard::new(&mut *enigo);
            guard.run_and_release(|g| {
                g.press_button(Button::Left)?;
                std::thread::sleep(Duration::from_millis(80));
                move_mouse_animated(g.device, x2, y2, true)?;
                std::thread::sleep(Duration::from_millis(80));
                Ok(())
            })?;
        }
        Action::Type { text, interval_ms } => {
            // Pure-ASCII bursts (URLs like `edge://...`, paths, commands) must land
            // as literal characters, never as phonetic pinyin in an open CJK IME.
            // Primary defense: inject UTF-16 code units via `KEYEVENTF_UNICODE`
            // (`wVk = 0`) so letters and `:` never pass through VkKeyScan virtual
            // keys / Shift chords that TSF pinyin intercepts (MS Pinyin converts
            // VkKeyScan bursts like `edge` into `须敷` and `:` into full-width `：`).
            // Secondary best-effort: `ImeAsciiGuard` lowers IMM32 open status where
            // an HIMC is reachable. Non-ASCII text (intended Chinese) is untouched.
            #[cfg(windows)]
            if text_needs_ime_bypass(text) {
                let _ime_guard = ImeAsciiGuard::engage();
                let unicode_ok = send_ascii_unicode_paced_windows(text, *interval_ms).is_ok();
                if unicode_ok {
                    return Ok(());
                }
            }
            if !try_batch_unicode_type(text, *interval_ms)? {
                // Qt/FreeCAD and some industrial apps ignore Unicode key events for
                // characters that need Shift (uppercase, (), {}, quotes...). Send
                // those as an explicit Shift press + base key instead.
                let delay = Duration::from_millis((*interval_ms).max(1));
                let mut unicode = String::new();
                for ch in text.chars() {
                    if ch.is_ascii() {
                        if !unicode.is_empty() {
                            enigo.text(&unicode).map_err(input_err)?;
                            unicode.clear();
                            std::thread::sleep(delay);
                        }
                        type_ascii_char(&mut enigo, ch)?;
                        std::thread::sleep(delay);
                    } else {
                        unicode.push(ch);
                    }
                }
                if !unicode.is_empty() {
                    enigo.text(&unicode).map_err(input_err)?;
                }
            }
        }
        Action::Key { combo } => key_combo(&mut enigo, combo)?,
        Action::Scroll { at, dx, dy } => {
            let (x, y) = phys(*at, scale);
            move_mouse_animated(&mut *enigo, x, y, false)?;
            crate::supervise::check_agent_control()?;
            crate::supervise::notify_click_ripple(x, y, RippleKind::Scroll, &label);
            if *dy != 0 {
                enigo.scroll(*dy, Axis::Vertical).map_err(input_err)?;
            }
            if *dx != 0 {
                enigo.scroll(*dx, Axis::Horizontal).map_err(input_err)?;
            }
        }
        Action::Screenshot
        | Action::Zoom { .. }
        | Action::Wait { .. }
        | Action::Done { .. }
        | Action::Fail { .. }
        | Action::RunCommand { .. }
        | Action::InvokeElement { .. }
        | Action::SetElementValue { .. }
        | Action::CallUser { .. } => {}
    }
    Ok(())
}

/// Current pointer position in physical pixels.
pub fn cursor_position() -> Result<(i32, i32)> {
    let enigo = enigo()?;
    enigo.location().map_err(input_err)
}

/// Press or release a mouse button without moving the pointer.
pub fn mouse_button(button: cua_core::MouseButton, down: bool) -> Result<()> {
    let _visual_guard = if down {
        let _sup = crate::supervise::ensure_for_input();
        crate::supervise::check_agent_control()?;
        crate::supervise::notify_action_start("按下鼠标", None);
        Some(ActionVisualGuard)
    } else {
        None
    };

    let held = crate::hold::Held::from_mouse_button(button);
    let mut enigo = enigo()?;
    let direction = if down {
        Direction::Press
    } else {
        Direction::Release
    };
    enigo
        .button(map_button(button), direction)
        .map_err(input_err)?;
    if down {
        crate::hold::mark_intentional(held);
    } else {
        crate::hold::clear_intentional(held);
    }
    Ok(())
}

/// Press or release a key or chord, e.g. `"shift"` or `"ctrl+shift"`.
pub fn key_state(combo: &str, down: bool) -> Result<()> {
    let _visual_guard = if down {
        let _sup = crate::supervise::ensure_for_input();
        crate::supervise::check_agent_control()?;
        crate::supervise::notify_action_start("按住按键", None);
        Some(ActionVisualGuard)
    } else {
        None
    };

    let mut enigo = enigo()?;
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(Error::InvalidAction("empty key combo".into()));
    }
    let direction = if down {
        Direction::Press
    } else {
        Direction::Release
    };
    let mut keys = Vec::new();
    for part in parts {
        let key = parse_modifier(part)
            .or_else(|| parse_key(part))
            .ok_or_else(|| Error::InvalidAction(format!("unknown key: {part}")))?;
        keys.push(key);
    }
    if down {
        let mut guard = InputGuard::new(&mut *enigo);
        let mut pressed: Vec<Option<crate::hold::Held>> = Vec::new();
        for key in keys {
            guard.press_key(key)?;
            pressed.push(crate::hold::Held::from_enigo_key(key));
        }
        // Success: caller wants them held down, disarm guard without releasing
        guard.held.clear();
        // First-layer bookkeeping (#15): mark only keys that were actually
        // pressed. A failed press returned above and the guard already
        // released whatever got through, so nothing gets marked.
        for h in pressed.into_iter().flatten() {
            crate::hold::mark_intentional(h);
        }
    } else {
        // Release in reverse order so chords unwind cleanly.
        keys.reverse();
        let held_keys: Vec<Option<crate::hold::Held>> = keys
            .iter()
            .map(|k| crate::hold::Held::from_enigo_key(*k))
            .collect();
        let mut errors = Vec::new();
        for (key, held) in keys.iter().zip(held_keys.iter()) {
            if let Err(e) = enigo.key(*key, direction) {
                errors.push(e.to_string());
            } else if let Some(h) = held {
                crate::hold::clear_intentional(*h);
            }
        }
        if !errors.is_empty() {
            return Err(Error::Input(format!(
                "failed to release {} key(s): {}",
                errors.len(),
                errors.join("; ")
            )));
        }
        // A key whose release failed keeps its intentional mark: the caller
        // gets the error and retries, and the sweep must not treat it as a
        // leaked hold until the caller gives up on it.
    }
    Ok(())
}

/// Base key for ASCII characters that need Shift on a US layout.
fn shifted_base(ch: char) -> Option<char> {
    Some(match ch {
        'A'..='Z' => ch.to_ascii_lowercase(),
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        '~' => '`',
        _ => return None,
    })
}

/// True when `text` is suitable for single-syscall Unicode batch injection:
/// long plain text (`>= 8` chars, `interval_ms <= 15`) without control chars
/// or shifted ASCII characters (which Qt/FreeCAD expect as explicit Shift chords).
pub(crate) fn can_batch_unicode_fast(text: &str, interval_ms: u64) -> bool {
    text.chars().count() >= 8
        && interval_ms <= 15
        && !text
            .chars()
            .any(|c| c.is_control() || shifted_base(c).is_some())
}

fn try_batch_unicode_type(text: &str, interval_ms: u64) -> Result<bool> {
    if !can_batch_unicode_fast(text, interval_ms) {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        send_unicode_batch_windows(text)?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

#[cfg(windows)]
fn send_ascii_unicode_paced_windows(text: &str, interval_ms: u64) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        VIRTUAL_KEY,
    };

    let pause = Duration::from_millis(interval_ms.clamp(2, 25));
    for ch in text.chars() {
        let mut inputs: Vec<INPUT> = Vec::with_capacity(2);
        for unit in ch.encode_utf16(&mut [0u16; 2]) {
            for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: *unit,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
        }
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(Error::Input(format!(
                "ASCII Unicode SendInput dispatched {sent}/{} events",
                inputs.len()
            )));
        }
        crate::takeover::note_agent_injected_events(sent as u64);
        std::thread::sleep(pause);
    }
    Ok(())
}

#[cfg(windows)]
fn send_unicode_batch_windows(text: &str) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        VIRTUAL_KEY,
    };

    let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
    }
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(Error::Input(format!(
            "SendInput batch dispatched {sent}/{} events",
            inputs.len()
        )));
    }
    crate::takeover::note_agent_injected_events(sent as u64);
    Ok(())
}

/// Sends a real human-like `Ctrl+Alt+<key>` chord through Win32 `SendInput`, stamping
/// every keyboard event with a one-time self-test cookie in `dwExtraInfo`.
///
/// Used exclusively by `supervise::run_self_test` (`pointer_control`/`human`
/// `action="self_test"`) so cua-hub's own `WH_KEYBOARD_LL` hook can tell this explicit
/// self-test apart from normal agent typing (`dwExtraInfo == 0`), which stays ignored.
#[cfg(windows)]
pub(crate) fn send_self_test_control_chord(vk: u16, cookie: u64) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_CONTROL, VK_MENU,
    };

    let send_one = |code: u16, flags: KEYBD_EVENT_FLAGS| -> Result<()> {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(code),
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: cookie as usize,
                },
            },
        };
        let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        if sent != 1 {
            return Err(Error::Input(format!(
                "self-test SendInput failed for vk {code:#x}: dispatched {sent}/1"
            )));
        }
        crate::takeover::note_agent_injected_events(1);
        std::thread::sleep(Duration::from_millis(25));
        Ok(())
    };

    let none = KEYBD_EVENT_FLAGS(0);
    send_one(VK_CONTROL.0, none)?;
    send_one(VK_MENU.0, none)?;
    send_one(vk, none)?;
    send_one(vk, KEYEVENTF_KEYUP)?;
    send_one(VK_MENU.0, KEYEVENTF_KEYUP)?;
    send_one(VK_CONTROL.0, KEYEVENTF_KEYUP)?;
    Ok(())
}

/// Common interface for keyboard, mouse button, and pointer movement injection.
pub trait InputDevice {
    fn send_key(&mut self, key: Key, direction: Direction) -> Result<()>;
    fn send_button(&mut self, button: Button, direction: Direction) -> Result<()>;
    fn send_move_mouse(&mut self, x: i32, y: i32, coordinate: Coordinate) -> Result<()>;
}

impl InputDevice for Enigo {
    fn send_key(&mut self, key: Key, direction: Direction) -> Result<()> {
        Keyboard::key(self, key, direction).map_err(input_err)
    }

    fn send_button(&mut self, button: Button, direction: Direction) -> Result<()> {
        Mouse::button(self, button, direction).map_err(input_err)
    }

    fn send_move_mouse(&mut self, x: i32, y: i32, coordinate: Coordinate) -> Result<()> {
        Mouse::move_mouse(self, x, y, coordinate).map_err(input_err)
    }
}

/// A held key or mouse button tracked for RAII release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldInput {
    Key(Key),
    Button(Button),
}

/// RAII Drop guard ensuring pressed keys and mouse buttons are released upon scope exit,
/// preventing stuck Shift/Ctrl/Alt or mouse buttons on error paths or panics.
pub struct InputGuard<'a, D: InputDevice = Enigo> {
    pub device: &'a mut D,
    pub held: Vec<HeldInput>,
}

impl<'a, D: InputDevice> InputGuard<'a, D> {
    pub fn new(device: &'a mut D) -> Self {
        Self {
            device,
            held: Vec::new(),
        }
    }

    pub fn press_key(&mut self, key: Key) -> Result<()> {
        self.device.send_key(key, Direction::Press)?;
        self.held.push(HeldInput::Key(key));
        Ok(())
    }

    pub fn press_button(&mut self, button: Button) -> Result<()> {
        self.device.send_button(button, Direction::Press)?;
        self.held.push(HeldInput::Button(button));
        Ok(())
    }

    /// Explicitly release all held inputs in reverse order (LIFO).
    /// If one fails, still makes a best-effort attempt to release the rest,
    /// and aggregates/reports any errors encountered.
    pub fn release_all(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        while let Some(item) = self.held.pop() {
            let res = match item {
                HeldInput::Key(k) => self.device.send_key(k, Direction::Release),
                HeldInput::Button(b) => self.device.send_button(b, Direction::Release),
            };
            if let Err(e) = res {
                errors.push(e.to_string());
            }
        }
        if !errors.is_empty() {
            return Err(Error::Input(format!(
                "failed to release {} held input(s): {}",
                errors.len(),
                errors.join("; ")
            )));
        }
        Ok(())
    }

    /// Execute a fallible operation and ensure all held inputs are released afterwards.
    /// If the operation fails, all held inputs are released, and if releasing also fails,
    /// both errors are combined into a descriptive error message.
    pub fn run_and_release<F, T>(&mut self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Self) -> Result<T>,
    {
        let res = f(self);
        let rel_res = self.release_all();
        match (res, rel_res) {
            (Ok(val), Ok(())) => Ok(val),
            (Ok(_), Err(rel_err)) => Err(rel_err),
            (Err(op_err), Ok(())) => Err(op_err),
            (Err(op_err), Err(rel_err)) => Err(Error::Input(format!(
                "{op_err}; additionally failed to release inputs: {rel_err}"
            ))),
        }
    }
}

impl<'a, D: InputDevice> Drop for InputGuard<'a, D> {
    fn drop(&mut self) {
        while let Some(item) = self.held.pop() {
            let _ = match item {
                HeldInput::Key(k) => self.device.send_key(k, Direction::Release),
                HeldInput::Button(b) => self.device.send_button(b, Direction::Release),
            };
        }
    }
}

/// Decide whether a typing burst must bypass an active CJK IME composition mode.
///
/// Pure-ASCII bursts that contain letters (URLs like `edge://...`, file paths,
/// shell commands, identifiers) are always intended to land as Latin characters,
/// never as phonetic pinyin candidates. Text containing non-ASCII characters
/// (e.g. Chinese prose or mixed pinyin) is left untouched so intentional Chinese
/// input keeps working.
pub fn text_needs_ime_bypass(text: &str) -> bool {
    !text.is_empty() && text.is_ascii() && text.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_mask_char(ch: char) -> bool {
    matches!(ch, '*' | '•' | '●' | '∙')
}

/// Truthful post-check for `type`: did a pure-ASCII burst produce text that could
/// not have come from direct Latin keystrokes (e.g. Chinese candidate characters
/// or full-width punctuation from an IME, or most letters swallowed by a candidate
/// window)?
///
/// Masked password fields (`•`, `*`) are explicitly excluded so masked readback
/// never triggers a false positive. Returns `false` whenever the field's text
/// cannot be read back, because unknown is not evidence of failure.
pub fn ascii_input_was_ime_corrupted(
    text: &str,
    before: Option<&str>,
    after: Option<&str>,
) -> bool {
    if !text_needs_ime_bypass(text) {
        return false;
    }
    let Some(after) = after else {
        return false;
    };

    let delta = match before {
        Some(prev) if !prev.is_empty() && after.starts_with(prev) => &after[prev.len()..],
        _ => {
            // Insertion into the middle or full-field replacement: compare the tail
            // window (wide enough for the burst plus minor completion noise).
            let keep_chars = text.chars().count().saturating_add(12);
            let total = after.chars().count();
            let skip = total.saturating_sub(keep_chars);
            let start_byte = after
                .char_indices()
                .nth(skip)
                .map(|(idx, _)| idx)
                .unwrap_or(after.len());
            &after[start_byte..]
        }
    };

    // 1) Non-ASCII characters (Han characters, full-width `：`/`／` punctuation,
    //    curly quotes) appearing in the delta of a pure-ASCII burst.
    let unexpected_non_ascii = delta
        .chars()
        .any(|c| !c.is_ascii() && !is_mask_char(c) && !c.is_whitespace());
    if unexpected_non_ascii {
        return true;
    }

    // 2) Most letters vanished into a candidate popup that got cancelled: the
    //    burst was ASCII-only and non-empty, yet almost nothing landed.
    let typed_len = text.chars().count();
    // Masked bullets (`•`, `*`) still count as landed characters for length checks.
    let landed_visible = delta.chars().filter(|c| !c.is_whitespace()).count();
    let expected_visible = text.chars().filter(|c| !c.is_whitespace()).count();
    typed_len >= 4 && expected_visible >= 4 && landed_visible * 2 < expected_visible
}

#[cfg(windows)]
struct ImeAsciiGuard {
    hwnd: windows::Win32::Foundation::HWND,
    himc: windows::Win32::UI::Input::Ime::HIMC,
    switched: bool,
}

#[cfg(windows)]
impl ImeAsciiGuard {
    fn inactive() -> Self {
        Self {
            hwnd: windows::Win32::Foundation::HWND::default(),
            himc: windows::Win32::UI::Input::Ime::HIMC::default(),
            switched: false,
        }
    }

    fn engage() -> Self {
        use windows::Win32::UI::Input::Ime::{
            ImmGetContext, ImmGetOpenStatus, ImmReleaseContext, ImmSetOpenStatus,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
        };

        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return Self::inactive();
            }
            // GetFocus() is thread-local and returns NULL from another process.
            // GetGUIThreadInfo resolves the real keyboard-focus HWND of the
            // foreground thread so we target the correct IME input context.
            let tid = GetWindowThreadProcessId(fg, None);
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let target = if GetGUIThreadInfo(tid, &mut info).is_ok() && !info.hwndFocus.0.is_null()
            {
                info.hwndFocus
            } else {
                fg
            };
            let himc = ImmGetContext(target);
            if himc.0.is_null() {
                return Self::inactive();
            }
            if !ImmGetOpenStatus(himc).as_bool() {
                let _ = ImmReleaseContext(target, himc);
                return Self::inactive();
            }
            if !ImmSetOpenStatus(himc, false).as_bool() {
                let _ = ImmReleaseContext(target, himc);
                return Self::inactive();
            }
            Self {
                hwnd: target,
                himc,
                switched: true,
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ImeAsciiGuard {
    fn drop(&mut self) {
        use windows::Win32::UI::Input::Ime::{ImmReleaseContext, ImmSetOpenStatus};
        unsafe {
            if self.switched {
                // Restore the user's original Chinese-input mode so we never leave
                // their IME silently switched to English after an automation step.
                let _ = ImmSetOpenStatus(self.himc, true);
            }
            if !self.himc.0.is_null() {
                let _ = ImmReleaseContext(self.hwnd, self.himc);
            }
        }
    }
}

fn type_ascii_char(enigo: &mut Enigo, ch: char) -> Result<()> {
    match ch {
        '\n' | '\r' => {
            enigo
                .key(Key::Return, Direction::Click)
                .map_err(input_err)?;
            return Ok(());
        }
        '\t' => {
            enigo.key(Key::Tab, Direction::Click).map_err(input_err)?;
            return Ok(());
        }
        _ => {}
    }
    if let Some(base) = shifted_base(ch) {
        let mut guard = InputGuard::new(enigo);
        guard.run_and_release(|g| {
            g.press_key(Key::Shift)?;
            g.device.send_key(Key::Unicode(base), Direction::Click)?;
            Ok(())
        })?;
    } else {
        enigo
            .key(Key::Unicode(ch), Direction::Click)
            .map_err(input_err)?;
    }
    Ok(())
}

fn phys(p: Point, scale: f32) -> (i32, i32) {
    (
        (p.x as f32 * scale).round() as i32,
        (p.y as f32 * scale).round() as i32,
    )
}

fn map_button(b: cua_core::MouseButton) -> Button {
    match b {
        cua_core::MouseButton::Left => Button::Left,
        cua_core::MouseButton::Right => Button::Right,
        cua_core::MouseButton::Middle => Button::Middle,
    }
}

/// Press, hold, release. A zero-duration click is accepted by menus but is
/// dropped or mis-hit by canvas/edit controls that sample the pointer on
/// press, so the hold is explicit.
fn press_release(enigo: &mut Enigo, button: Button, hold_ms: u64) -> Result<()> {
    let mut guard = InputGuard::new(enigo);
    guard.run_and_release(|g| {
        g.press_button(button)?;
        std::thread::sleep(Duration::from_millis(hold_ms));
        Ok(())
    })
}

fn input_err(e: impl std::fmt::Display) -> Error {
    Error::Input(e.to_string())
}

/// Press a chord like `ctrl+c`, `alt+Tab`, `Return`.
fn key_combo(enigo: &mut Enigo, combo: &str) -> Result<()> {
    key_combo_with_device(enigo, combo)
}

fn key_combo_with_device<D: InputDevice>(device: &mut D, combo: &str) -> Result<()> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(Error::InvalidAction(format!("empty key combo: {combo}")));
    }

    let (mods, key_name) = parts.split_at(parts.len() - 1);
    let key = parse_key(key_name[0])
        .ok_or_else(|| Error::InvalidAction(format!("unknown key: {}", key_name[0])))?;

    let mut guard = InputGuard::new(device);
    guard.run_and_release(|g| {
        for m in mods {
            if let Some(k) = parse_modifier(m) {
                g.press_key(k)?;
            } else {
                return Err(Error::InvalidAction(format!("unknown modifier: {m}")));
            }
        }

        g.device.send_key(key, Direction::Click)?;
        std::thread::sleep(Duration::from_millis(20));
        Ok(())
    })
}

fn parse_modifier(name: &str) -> Option<Key> {
    match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(Key::Control),
        "alt" | "option" | "opt" => Some(Key::Alt),
        "shift" => Some(Key::Shift),
        "meta" | "win" | "cmd" | "super" => Some(Key::Meta),
        _ => None,
    }
}

fn parse_key(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    let k = match lower.as_str() {
        "enter" | "return" => Key::Return,
        "tab" => Key::Tab,
        "space" => Key::Space,
        "esc" | "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "page_up" => Key::PageUp,
        "pagedown" | "page_down" => Key::PageDown,
        "up" | "arrowup" => Key::UpArrow,
        "down" | "arrowdown" => Key::DownArrow,
        "left" | "arrowleft" => Key::LeftArrow,
        "right" | "arrowright" => Key::RightArrow,
        "capslock" => Key::CapsLock,
        "meta" | "win" | "super" | "cmd" => Key::Meta,
        "ctrl" | "control" => Key::Control,
        "alt" | "option" | "opt" => Key::Alt,
        "shift" => Key::Shift,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        _ => {
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Key::Unicode(c),
                _ => return None,
            }
        }
    };
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_shifted_keys_but_not_plain_ones() {
        assert_eq!(shifted_base('A'), Some('a'));
        assert_eq!(shifted_base('Z'), Some('z'));
        assert_eq!(shifted_base('('), Some('9'));
        assert_eq!(shifted_base(')'), Some('0'));
        assert_eq!(shifted_base('?'), Some('/'));
        assert_eq!(shifted_base('"'), Some('\''));
        assert_eq!(shifted_base('a'), None);
        assert_eq!(shifted_base('1'), None);
        assert_eq!(shifted_base(' '), None);
    }

    #[derive(Default)]
    struct MockDevice {
        events: Vec<(String, Direction)>,
        fail_press: Option<String>,
        fail_release: Option<String>,
        fail_move: bool,
    }

    impl InputDevice for MockDevice {
        fn send_key(&mut self, key: Key, direction: Direction) -> Result<()> {
            let name = format!("{key:?}");
            if direction == Direction::Press && self.fail_press.as_deref() == Some(&name) {
                return Err(Error::Input(format!("simulated press failure on {name}")));
            }
            if direction == Direction::Release && self.fail_release.as_deref() == Some(&name) {
                return Err(Error::Input(format!("simulated release failure on {name}")));
            }
            self.events.push((name, direction));
            Ok(())
        }

        fn send_button(&mut self, button: Button, direction: Direction) -> Result<()> {
            let name = format!("{button:?}");
            if direction == Direction::Press && self.fail_press.as_deref() == Some(&name) {
                return Err(Error::Input(format!("simulated press failure on {name}")));
            }
            if direction == Direction::Release && self.fail_release.as_deref() == Some(&name) {
                return Err(Error::Input(format!("simulated release failure on {name}")));
            }
            self.events.push((name, direction));
            Ok(())
        }

        fn send_move_mouse(&mut self, _x: i32, _y: i32, _coordinate: Coordinate) -> Result<()> {
            if self.fail_move {
                return Err(Error::Input("simulated move failure".into()));
            }
            self.events.push(("mouse_move".into(), Direction::Press));
            Ok(())
        }
    }

    #[test]
    fn test_empty_key_combo_returns_error() {
        let mut mock = MockDevice::default();
        let res = key_combo_with_device(&mut mock, "   ");
        assert!(res.is_err());
    }

    #[test]
    fn test_key_combo_invalid_modifier_unwinds_pressed_keys() {
        let mut mock = MockDevice::default();
        let res = key_combo_with_device(&mut mock, "ctrl+nonexistent_modifier+c");
        assert!(res.is_err());
        let err_str = res.unwrap_err().to_string();
        assert!(err_str.contains("unknown modifier"), "{err_str}");

        assert_eq!(
            mock.events,
            vec![
                (format!("{:?}", Key::Control), Direction::Press),
                (format!("{:?}", Key::Control), Direction::Release),
            ]
        );
    }

    #[test]
    fn test_input_guard_run_and_release_success() {
        let mut mock = MockDevice::default();
        let mut guard = InputGuard::new(&mut mock);
        let res = guard.run_and_release(|g| {
            g.press_key(Key::Shift)?;
            assert_eq!(g.held.len(), 1);
            Ok(42)
        });
        assert_eq!(res.unwrap(), 42);
        assert!(guard.held.is_empty());
        assert_eq!(
            guard.device.events,
            vec![
                (format!("{:?}", Key::Shift), Direction::Press),
                (format!("{:?}", Key::Shift), Direction::Release),
            ]
        );
    }

    #[test]
    fn test_input_guard_run_and_release_error_unwinds() {
        let mut mock = MockDevice::default();
        let mut guard = InputGuard::new(&mut mock);
        let res: Result<()> = guard.run_and_release(|g| {
            g.press_key(Key::Shift)?;
            g.press_button(Button::Left)?;
            assert_eq!(g.held.len(), 2);
            Err(Error::Input("simulated action failure".into()))
        });
        assert!(res.is_err());
        let err_str = res.unwrap_err().to_string();
        assert!(err_str.contains("simulated action failure"), "{err_str}");
        assert!(guard.held.is_empty(), "guard must be released after error");
        assert_eq!(
            guard.device.events,
            vec![
                (format!("{:?}", Key::Shift), Direction::Press),
                (format!("{:?}", Button::Left), Direction::Press),
                (format!("{:?}", Button::Left), Direction::Release),
                (format!("{:?}", Key::Shift), Direction::Release),
            ]
        );
    }

    #[test]
    fn test_input_guard_best_effort_release_and_aggregate_errors() {
        let mut mock = MockDevice {
            fail_release: Some(format!("{:?}", Button::Left)),
            ..Default::default()
        };
        let mut guard = InputGuard::new(&mut mock);
        let res: Result<()> = guard.run_and_release(|g| {
            g.press_key(Key::Shift)?;
            g.press_button(Button::Left)?;
            Err(Error::Input("action failed".into()))
        });
        assert!(res.is_err());
        let err = res.unwrap_err().to_string();
        assert!(err.contains("action failed"), "{err}");
        assert!(err.contains("failed to release"), "{err}");
        assert!(
            guard
                .device
                .events
                .contains(&(format!("{:?}", Key::Shift), Direction::Release)),
            "Shift release must still have executed despite Button::Left release failure"
        );
    }

    #[test]
    fn test_drop_guard_releases_held_inputs_on_scope_exit() {
        let mut mock = MockDevice::default();
        {
            let mut guard = InputGuard::new(&mut mock);
            guard.press_key(Key::Alt).unwrap();
            guard.press_button(Button::Right).unwrap();
        }
        assert_eq!(
            mock.events,
            vec![
                (format!("{:?}", Key::Alt), Direction::Press),
                (format!("{:?}", Button::Right), Direction::Press),
                (format!("{:?}", Button::Right), Direction::Release),
                (format!("{:?}", Key::Alt), Direction::Release),
            ]
        );
    }

    #[test]
    fn batch_unicode_eligibility_preserves_shifted_ascii_compat() {
        assert!(!can_batch_unicode_fast("short", 8));
        assert!(!can_batch_unicode_fast("hello world", 25));
        assert!(!can_batch_unicode_fast("HelloWorld", 8));
        assert!(!can_batch_unicode_fast("hello(world)", 8));
        assert!(!can_batch_unicode_fast("line1\nline2line3", 8));
        assert!(can_batch_unicode_fast("hello world 1234", 8));
        assert!(can_batch_unicode_fast("打开记事本并输入系统状态", 8));
    }

    #[test]
    fn apply_refuses_desktop_input_when_human_holds_control() {
        let _guard = control::tests::TEST_CONTROL_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join("cua-hub-test-input-gate-prefs.json");
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        control::reset_for_tests();
        crate::supervise::global_state().reset_running();

        let _ = crate::supervise::set_owner(ControlOwner::Human);
        let err = apply(
            &Action::Click {
                at: Point::new(100, 100),
                button: MouseButton::Left,
                double: false,
            },
            1.0,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("control_held_by_human"), "{err}");

        crate::supervise::global_state().reset_running();
        control::reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn ime_bypass_only_targets_pure_ascii_bursts() {
        assert!(text_needs_ime_bypass("edge://extensions"));
        assert!(text_needs_ime_bypass("D:\\mcp-web-bridge\\extension"));
        assert!(text_needs_ime_bypass("hello world"));
        assert!(!text_needs_ime_bypass(""));
        assert!(!text_needs_ime_bypass("打开记事本"));
        assert!(!text_needs_ime_bypass("hello 世界"));
        assert!(!text_needs_ime_bypass("12345"));
    }

    #[test]
    fn ascii_ime_corruption_detects_han_and_fullwidth_and_dropped_letters() {
        // Reproduces the exact observed failure: `edge` became pinyin candidate `须敷：`
        // before the rest of the URL landed in the box.
        assert!(ascii_input_was_ime_corrupted(
            "edge://extensions",
            Some(""),
            Some("须敷：/extensions")
        ));
        // Suffix delta after pre-existing text.
        assert!(ascii_input_was_ime_corrupted(
            "edge",
            Some("prefix "),
            Some("prefix 须敷")
        ));
        // Letters mostly swallowed by cancelled candidate composition.
        assert!(ascii_input_was_ime_corrupted(
            "extensions",
            Some(""),
            Some("s")
        ));
        // Normal ASCII landing must NOT be flagged (with whitespace, punctuation, URLs).
        assert!(!ascii_input_was_ime_corrupted(
            "edge://extensions",
            Some(""),
            Some("edge://extensions")
        ));
        assert!(!ascii_input_was_ime_corrupted(
            "hello world",
            Some("say: "),
            Some("say: hello world")
        ));
        // Middle insertion / full replacement with identical ASCII still clean.
        assert!(!ascii_input_was_ime_corrupted(
            "path",
            Some("ab"),
            Some("apathb")
        ));
        // Password-masked fields use bullets, which are expected masking, not Han.
        assert!(!ascii_input_was_ime_corrupted(
            "secretpass",
            Some(""),
            Some("••••••••••")
        ));
        // Unreadable field (None after) is unverifiable, not a failure.
        assert!(!ascii_input_was_ime_corrupted("edge://x", Some(""), None));
        // Intentional Chinese input is never checked as IME corruption.
        assert!(!ascii_input_was_ime_corrupted(
            "你好",
            Some(""),
            Some("你好")
        ));
    }

    #[test]
    fn instant_mode_compresses_click_dwell_and_hold() {
        let mut prefs = control::ControlPreferences::default();
        assert_eq!(prefs.motion, PointerMotion::Instant);
        assert_eq!(click_timings_ms(&prefs), (10, 12));

        prefs.motion = PointerMotion::Smooth;
        assert_eq!(click_timings_ms(&prefs), (55, 40));
    }
}
