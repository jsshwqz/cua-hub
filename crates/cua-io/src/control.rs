//! Human/AI control lease preferences and smooth teach-mode pointer trajectory planning.
//!
//! Centralises two user-facing interaction controls:
//! 1. **Control policy & ownership**: whether the AI auto-resumes after human
//!    idle (`auto_yield`), locks to the human until explicitly switched back
//!    (`manual`), or runs unobstructed in background (`unrestricted`).
//! 2. **Teach-mode pointer motion**: smooth eased interpolation between screen
//!    points (with linear interpolation for drags) vs instant jumps.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// How desktop keyboard/mouse control is arbitrated between human and agent.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ControlPolicy {
    /// Human input pauses the agent; the human stays in control until manually
    /// switched back (`Ctrl+Alt+M`, control bar `[人工控]`/`[AI 控]`, or `pointer_control`).
    #[serde(rename = "manual")]
    ManualSwitch,
    /// Human input pauses the agent, and the agent resumes automatically after
    /// `auto_resume_ms` of human inactivity (unless manually locked).
    #[default]
    #[serde(rename = "auto_yield")]
    AutoYield,
    /// Background automation: supervision bar, hooks and control gate stand down.
    #[serde(rename = "unrestricted")]
    Unrestricted,
}

impl ControlPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ManualSwitch => "manual",
            Self::AutoYield => "auto_yield",
            Self::Unrestricted => "unrestricted",
        }
    }
}

/// Who currently holds the desktop keyboard/mouse lease.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlOwner {
    #[serde(rename = "agent")]
    Agent,
    #[serde(rename = "human")]
    Human,
}

impl ControlOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }
}

/// Pointer movement style when the agent executes mouse actions.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PointerMotion {
    /// Smooth eased cursor glide so the user can follow and learn every step.
    #[serde(rename = "smooth")]
    Smooth,
    /// Direct teleportation to target coordinates with no glide delay (default).
    #[default]
    #[serde(rename = "instant")]
    Instant,
}

impl PointerMotion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::Instant => "instant",
        }
    }
}

/// Visual pulse style triggered on the capture-immune cursor halo overlay.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RippleKind {
    LeftClick,
    DoubleClick,
    RightClick,
    MiddleClick,
    Drag,
    Scroll,
    Keyboard,
    UiaInvoke,
}

/// Non-obstructive click-through visual indicator mode (decoupled from supervision hooks/bar).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VisualMode {
    /// 4-edge aurora border glow + original 2nd virtual pointer & target highlight (default).
    #[default]
    #[serde(rename = "ambient")]
    Ambient,
    /// Original 2nd virtual pointer & target highlight only (no screen-edge border).
    #[serde(rename = "cursor_only")]
    CursorOnly,
    /// 4-edge aurora border glow only (no virtual pointer).
    #[serde(rename = "border_only")]
    BorderOnly,
    /// Completely silent: neither edge border nor virtual pointer is shown.
    #[serde(rename = "off")]
    Off,
}

impl VisualMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ambient => "ambient",
            Self::CursorOnly => "cursor_only",
            Self::BorderOnly => "border_only",
            Self::Off => "off",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Ambient => "极光边线 + 虚拟指针",
            Self::CursorOnly => "仅虚拟第2指针",
            Self::BorderOnly => "仅四边极光线",
            Self::Off => "已关闭视觉提示",
        }
    }

    pub fn shows_cursor(self) -> bool {
        matches!(self, Self::Ambient | Self::CursorOnly)
    }

    pub fn shows_border(self) -> bool {
        matches!(self, Self::Ambient | Self::BorderOnly)
    }

    pub fn next(self) -> Self {
        match self {
            Self::Ambient => Self::CursorOnly,
            Self::CursorOnly => Self::BorderOnly,
            Self::BorderOnly => Self::Off,
            Self::Off => Self::Ambient,
        }
    }
}

/// Persistent + env-overridable preferences for control lease and visual pointer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlPreferences {
    pub policy: ControlPolicy,
    pub motion: PointerMotion,
    /// Set once the user explicitly chooses pointer motion (bar `[极速]/[教学]`, hotkey, or MCP `motion`).
    /// While `false`, `--pointer-motion` / `CUA_HUB_POINTER_MOTION` only act as startup defaults.
    #[serde(default)]
    pub motion_manual: bool,
    pub visual_cursor: bool,
    pub visual_mode: VisualMode,
    pub auto_resume_ms: u64,
    pub glide_min_ms: u64,
    pub glide_max_ms: u64,
    pub click_dwell_ms: u64,
    pub auto_release_after_action: bool,
    /// Shared cross-process explicit human lock (`true` = human holds desktop lease).
    pub manual_hold: bool,
    /// Explicit human hotkey takeover flag (`true` = lock was engaged by a physical
    /// control-switch hotkey, NOT by programmatic/MCP `release`). AI MCP `acquire`/`toggle`
    /// must not clear this flag; only physical hotkey, tray, or bar hand-back clears it.
    #[serde(default)]
    pub operator_hold: bool,
    /// Shared cross-process paused flag (`true` = agent is paused).
    pub control_paused: bool,
    /// Shared cross-process stopped flag (`true` = stopped by human).
    pub control_stopped: bool,
    /// Last human input timestamp (epoch ms) shared across processes for cross-process idle auto-resume.
    #[serde(default)]
    pub last_human_ms: u64,
    /// Cross-process hotkey dedupe key + timestamp (prevents WM_HOTKEY + LL hook double-toggle).
    pub hotkey_dedupe_key: String,
    pub hotkey_dedupe_ms: u64,
    /// `GetTickCount64()` deadline before which physical mouse-move re-lock after explicit handback is ignored.
    pub handback_until_ms: u64,
}

impl Default for ControlPreferences {
    fn default() -> Self {
        Self {
            policy: ControlPolicy::AutoYield,
            motion: PointerMotion::Instant,
            motion_manual: false,
            visual_cursor: true,
            visual_mode: VisualMode::Ambient,
            auto_resume_ms: 2500,
            glide_min_ms: 140,
            glide_max_ms: 380,
            click_dwell_ms: 55,
            auto_release_after_action: false,
            manual_hold: false,
            operator_hold: false,
            control_paused: false,
            control_stopped: false,
            last_human_ms: 0,
            hotkey_dedupe_key: String::new(),
            hotkey_dedupe_ms: 0,
            handback_until_ms: 0,
        }
    }
}

/// A planned sequence of intermediate cursor coordinates and inter-step dwell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointerPath {
    pub points: Vec<(i32, i32)>,
    pub step_delay_ms: u64,
}

struct PrefsCache {
    prefs: ControlPreferences,
    last_checked: Instant,
    last_mtime: Option<SystemTime>,
}

const PREFS_RELOAD_INTERVAL: Duration = Duration::from_millis(50);

static PREFS_STORE: OnceLock<Mutex<Option<PrefsCache>>> = OnceLock::new();

fn prefs_mutex() -> &'static Mutex<Option<PrefsCache>> {
    PREFS_STORE.get_or_init(|| Mutex::new(None))
}

fn read_prefs_mtime() -> Option<SystemTime> {
    prefs_path()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
}

/// Path where user control preferences are persisted across restarts.
pub fn prefs_path() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("CUA_HUB_PREFS_PATH") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    #[cfg(windows)]
    {
        std::env::var("APPDATA").ok().map(|base| {
            PathBuf::from(base)
                .join("cua-hub")
                .join("control_prefs.json")
        })
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("cua-hub")
                        .join("control_prefs.json"),
                );
            }
        }
        std::env::var("HOME").ok().map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("cua-hub")
                .join("control_prefs.json")
        })
    }
}

pub fn parse_policy(raw: &str) -> Option<ControlPolicy> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" | "manual_switch" | "manual-switch" => Some(ControlPolicy::ManualSwitch),
        "auto" | "auto_yield" | "auto-yield" | "yield" => Some(ControlPolicy::AutoYield),
        "unrestricted" | "background" | "none" | "off" => Some(ControlPolicy::Unrestricted),
        _ => None,
    }
}

pub fn parse_motion(raw: &str) -> Option<PointerMotion> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "smooth" | "teach" | "visible" | "glide" => Some(PointerMotion::Smooth),
        "instant" | "fast" | "direct" | "jump" => Some(PointerMotion::Instant),
        _ => None,
    }
}

pub fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

pub fn parse_visual_mode(raw: &str) -> Option<VisualMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ambient" | "both" | "full" | "all" | "on" | "true" | "1" => Some(VisualMode::Ambient),
        "cursor" | "cursor_only" | "cursor-only" | "pointer" => Some(VisualMode::CursorOnly),
        "border" | "border_only" | "border-only" | "frame" | "edge" => Some(VisualMode::BorderOnly),
        "off" | "none" | "false" | "0" | "hidden" => Some(VisualMode::Off),
        _ => None,
    }
}

/// Apply standard `CUA_HUB_*` environment overrides onto `prefs`.
pub fn apply_env_overrides(
    prefs: &mut ControlPreferences,
    env_fn: impl Fn(&str) -> Option<String>,
) {
    if let Some(raw) = env_fn("CUA_HUB_CONTROL_POLICY") {
        if let Some(policy) = parse_policy(&raw) {
            prefs.policy = policy;
        }
    }
    if let Some(raw) = env_fn("CUA_HUB_POINTER_MOTION") {
        if let Some(motion) = parse_motion(&raw) {
            prefs.motion = motion;
        }
    }
    if let Some(raw) = env_fn("CUA_HUB_VISUAL_CURSOR") {
        if let Some(v) = parse_bool_flag(&raw) {
            prefs.visual_cursor = v;
        }
    }
    if let Some(raw) = env_fn("CUA_HUB_VISUAL_MODE") {
        if let Some(mode) = parse_visual_mode(&raw) {
            prefs.visual_mode = mode;
        }
    }
    if let Some(raw) = env_fn("CUA_HUB_AUTO_RESUME_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            prefs.auto_resume_ms = ms.clamp(200, 60_000);
        }
    }
    if let Some(raw) = env_fn("CUA_HUB_AUTO_RELEASE") {
        if let Some(v) = parse_bool_flag(&raw) {
            prefs.auto_release_after_action = v;
        }
    }
}

fn load_persisted_prefs() -> ControlPreferences {
    let mut prefs = prefs_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str::<ControlPreferences>(&raw).ok())
        .unwrap_or_default();
    prefs.auto_resume_ms = prefs.auto_resume_ms.clamp(200, 60_000);
    prefs
}

fn save_persisted_prefs(prefs: &ControlPreferences) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(prefs) {
        // Atomic replace so concurrent cua-hub processes never read half-written JSON.
        let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Reloads `control_prefs.json` from disk immediately whenever its mtime changed (no throttle),
/// updating the local cache so control-lease checks across processes react within milliseconds.
fn last_reloaded_path() -> &'static std::sync::Mutex<Option<PathBuf>> {
    static P: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> = std::sync::OnceLock::new();
    P.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn refresh_prefs_if_disk_changed() {
    let mut guard = prefs_mutex().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(cache) = guard.as_mut() {
        let cur_path = prefs_path();
        let path_changed = {
            let mut prev = last_reloaded_path()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let changed = *prev != cur_path;
            *prev = cur_path.clone();
            changed
        };
        let disk_mtime = read_prefs_mtime();
        if path_changed || disk_mtime != cache.last_mtime {
            if let Some(raw) = prefs_path().and_then(|p| std::fs::read_to_string(p).ok()) {
                if let Ok(mut fresh) = serde_json::from_str::<ControlPreferences>(&raw) {
                    fresh.auto_resume_ms = fresh.auto_resume_ms.clamp(200, 60_000);
                    cache.prefs = fresh;
                    cache.last_mtime = disk_mtime;
                }
            } else {
                // File removed: reset to defaults.
                cache.prefs = ControlPreferences::default();
                cache.last_mtime = disk_mtime;
            }
        }
        cache.last_checked = Instant::now();
    } else {
        drop(guard);
        let _ = current_prefs();
    }
}

/// Reads preferences fresh from disk bypassing the cache (used inside the cross-process mutex).
/// Falls back to current cached in-memory preferences when the prefs file does not exist yet.
pub fn read_prefs_fresh() -> ControlPreferences {
    if let Some(mut fresh) = prefs_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<ControlPreferences>(&s).ok())
    {
        fresh.auto_resume_ms = fresh.auto_resume_ms.clamp(200, 60_000);
        let mut guard = prefs_mutex().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(cache) = guard.as_mut() {
            cache.prefs = fresh.clone();
            cache.last_mtime = read_prefs_mtime();
            cache.last_checked = Instant::now();
        }
        fresh
    } else {
        current_prefs()
    }
}

/// Applies `CUA_HUB_*` env overrides, except when the user already made an explicit
/// runtime motion choice (`motion_manual == true`): then the persisted `(motion, visual_cursor)`
/// pair wins over startup `--pointer-motion` / `CUA_HUB_POINTER_MOTION` defaults.
fn apply_effective_env_overrides(base: &mut ControlPreferences) {
    let persisted_motion = base.motion;
    let persisted_visual_cursor = base.visual_cursor;
    let motion_manual = base.motion_manual;
    apply_env_overrides(base, |k| std::env::var(k).ok());
    if motion_manual {
        base.motion = persisted_motion;
        base.visual_cursor = persisted_visual_cursor;
    }
}

/// Returns effective preferences (persisted or updated in-memory + live env overrides).
/// Automatically reloads `control_prefs.json` across `cua-hub` processes when modified on disk
/// (throttled to once every 50ms), so clicking any control bar, hotkey, or pointer_control updates
/// all running `cua-hub` servers (HTTP, SSE, stdio) seamlessly.
pub fn current_prefs() -> ControlPreferences {
    let mut base = {
        let mut guard = prefs_mutex().lock().unwrap_or_else(|p| p.into_inner());
        let cache = guard.get_or_insert_with(|| PrefsCache {
            prefs: load_persisted_prefs(),
            last_checked: Instant::now(),
            last_mtime: read_prefs_mtime(),
        });
        if cache.last_checked.elapsed() >= PREFS_RELOAD_INTERVAL {
            cache.last_checked = Instant::now();
            let disk_mtime = read_prefs_mtime();
            if disk_mtime != cache.last_mtime {
                cache.prefs = load_persisted_prefs();
                cache.last_mtime = disk_mtime;
            }
        }
        cache.prefs.clone()
    };
    apply_effective_env_overrides(&mut base);
    base
}

/// Mutate process-wide preferences and optionally persist to disk.
pub fn update_prefs(f: impl FnOnce(&mut ControlPreferences), persist: bool) -> ControlPreferences {
    let updated = {
        let mut guard = prefs_mutex().lock().unwrap_or_else(|p| p.into_inner());
        let cache = guard.get_or_insert_with(|| PrefsCache {
            prefs: load_persisted_prefs(),
            last_checked: Instant::now(),
            last_mtime: read_prefs_mtime(),
        });
        // Refresh from disk first if another process modified prefs since our last read,
        // so mutating a few fields here does not clobber concurrent cross-process updates.
        let disk_mtime = read_prefs_mtime();
        if persist {
            // Unconditional fresh read on persisted writes eliminates same-timestamp clobber races.
            if let Some(fresh) = prefs_path()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|raw| serde_json::from_str::<ControlPreferences>(&raw).ok())
            {
                cache.prefs = fresh;
            }
            cache.last_mtime = disk_mtime;
        } else if disk_mtime != cache.last_mtime {
            cache.prefs = load_persisted_prefs();
            cache.last_mtime = disk_mtime;
        }
        f(&mut cache.prefs);
        cache.prefs.auto_resume_ms = cache.prefs.auto_resume_ms.clamp(200, 60_000);
        if persist {
            save_persisted_prefs(&cache.prefs);
            cache.last_mtime = read_prefs_mtime();
        }
        cache.last_checked = Instant::now();
        cache.prefs.clone()
    };
    let mut effective = updated;
    apply_effective_env_overrides(&mut effective);
    effective
}

pub fn current_policy() -> ControlPolicy {
    current_prefs().policy
}

pub fn current_motion() -> PointerMotion {
    current_prefs().motion
}

pub fn visual_cursor_enabled() -> bool {
    let prefs = current_prefs();
    prefs.visual_cursor && prefs.visual_mode.shows_cursor()
}

pub fn visual_border_enabled() -> bool {
    current_prefs().visual_mode.shows_border()
}

pub fn current_visual_mode() -> VisualMode {
    current_prefs().visual_mode
}

pub fn set_visual_mode(mode: VisualMode) -> ControlPreferences {
    update_prefs(
        |prefs| {
            prefs.visual_mode = mode;
            prefs.visual_cursor = mode != VisualMode::Off;
        },
        true,
    )
}

pub fn cycle_visual_mode() -> ControlPreferences {
    update_prefs(
        |prefs| {
            prefs.visual_mode = prefs.visual_mode.next();
            prefs.visual_cursor = prefs.visual_mode != VisualMode::Off;
        },
        true,
    )
}

/// Toggle visible teach mode (`Smooth + visual_cursor` <-> `Instant + hidden`) and persist.
pub fn toggle_teach_mode() -> ControlPreferences {
    update_prefs(
        |prefs| {
            prefs.motion_manual = true;
            let currently_teach = prefs.motion == PointerMotion::Smooth && prefs.visual_cursor;
            if currently_teach {
                prefs.motion = PointerMotion::Instant;
                prefs.visual_cursor = false;
            } else {
                prefs.motion = PointerMotion::Smooth;
                prefs.visual_cursor = true;
                if prefs.visual_mode == VisualMode::Off {
                    prefs.visual_mode = VisualMode::Ambient;
                }
            }
        },
        true,
    )
}

#[cfg(test)]
pub fn reset_for_tests() {
    let mut guard = prefs_mutex().lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some(PrefsCache {
        prefs: ControlPreferences::default(),
        last_checked: Instant::now(),
        last_mtime: None,
    });
}

/// Plan a smooth cubic ease-out trajectory with a subtle perpendicular arc.
pub fn plan_pointer_path(
    from: (i32, i32),
    to: (i32, i32),
    min_ms: u64,
    max_ms: u64,
) -> PointerPath {
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 3.0 {
        return PointerPath {
            points: vec![to],
            step_delay_ms: 0,
        };
    }

    let safe_max = max_ms.max(min_ms);
    let duration_ms = (min_ms + (dist / 4.5).round() as u64).clamp(min_ms, safe_max);
    let steps = ((duration_ms / 12) as usize).clamp(6, 42);
    let step_delay_ms = (duration_ms / steps as u64).max(4);

    let perp_x = -dy / dist;
    let perp_y = dx / dist;
    let bow_amp = (dist * 0.05).clamp(0.0, 24.0);

    let mut points = Vec::with_capacity(steps);
    for i in 1..=steps {
        if i == steps {
            points.push(to);
            break;
        }
        let t = i as f64 / steps as f64;
        let ease = 1.0 - (1.0 - t).powi(3);
        let arc = bow_amp * 4.0 * ease * (1.0 - ease);
        let px = (from.0 as f64 + dx * ease + perp_x * arc).round() as i32;
        let py = (from.1 as f64 + dy * ease + perp_y * arc).round() as i32;
        points.push((px, py));
    }

    PointerPath {
        points,
        step_delay_ms,
    }
}

/// Plan a straight-line trajectory for drag operations so sliders/selections stay on track.
pub fn plan_linear_drag_path(
    from: (i32, i32),
    to: (i32, i32),
    min_ms: u64,
    max_ms: u64,
) -> PointerPath {
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 3.0 {
        return PointerPath {
            points: vec![to],
            step_delay_ms: 0,
        };
    }

    let safe_max = max_ms.max(min_ms);
    let duration_ms = (min_ms + (dist / 4.5).round() as u64).clamp(min_ms, safe_max);
    let steps = ((duration_ms / 12) as usize).clamp(6, 42);
    let step_delay_ms = (duration_ms / steps as u64).max(4);

    let mut points = Vec::with_capacity(steps);
    for i in 1..=steps {
        if i == steps {
            points.push(to);
            break;
        }
        let t = i as f64 / steps as f64;
        let px = (from.0 as f64 + dx * t).round() as i32;
        let py = (from.1 as f64 + dy * t).round() as i32;
        points.push((px, py));
    }

    PointerPath {
        points,
        step_delay_ms,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    pub(crate) static TEST_CONTROL_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn parses_policy_motion_and_bool_variants() {
        assert_eq!(parse_policy("manual"), Some(ControlPolicy::ManualSwitch));
        assert_eq!(
            parse_policy("manual_switch"),
            Some(ControlPolicy::ManualSwitch)
        );
        assert_eq!(parse_policy("auto_yield"), Some(ControlPolicy::AutoYield));
        assert_eq!(parse_policy("auto"), Some(ControlPolicy::AutoYield));
        assert_eq!(
            parse_policy("unrestricted"),
            Some(ControlPolicy::Unrestricted)
        );
        assert_eq!(
            parse_policy("background"),
            Some(ControlPolicy::Unrestricted)
        );
        assert_eq!(parse_policy("unknown"), None);

        assert_eq!(parse_motion("smooth"), Some(PointerMotion::Smooth));
        assert_eq!(parse_motion("teach"), Some(PointerMotion::Smooth));
        assert_eq!(parse_motion("instant"), Some(PointerMotion::Instant));
        assert_eq!(parse_motion("fast"), Some(PointerMotion::Instant));
        assert_eq!(parse_motion("weird"), None);

        assert_eq!(parse_bool_flag("true"), Some(true));
        assert_eq!(parse_bool_flag("1"), Some(true));
        assert_eq!(parse_bool_flag("OFF"), Some(false));
        assert_eq!(parse_bool_flag("0"), Some(false));
        assert_eq!(parse_bool_flag("maybe"), None);

        assert_eq!(parse_visual_mode("ambient"), Some(VisualMode::Ambient));
        assert_eq!(parse_visual_mode("both"), Some(VisualMode::Ambient));
        assert_eq!(
            parse_visual_mode("cursor_only"),
            Some(VisualMode::CursorOnly)
        );
        assert_eq!(parse_visual_mode("pointer"), Some(VisualMode::CursorOnly));
        assert_eq!(
            parse_visual_mode("border_only"),
            Some(VisualMode::BorderOnly)
        );
        assert_eq!(parse_visual_mode("edge"), Some(VisualMode::BorderOnly));
        assert_eq!(parse_visual_mode("off"), Some(VisualMode::Off));
        assert_eq!(parse_visual_mode("invalid"), None);

        assert_eq!(VisualMode::Ambient.next(), VisualMode::CursorOnly);
        assert_eq!(VisualMode::CursorOnly.next(), VisualMode::BorderOnly);
        assert_eq!(VisualMode::BorderOnly.next(), VisualMode::Off);
        assert_eq!(VisualMode::Off.next(), VisualMode::Ambient);
        assert!(VisualMode::Ambient.shows_cursor() && VisualMode::Ambient.shows_border());
        assert!(VisualMode::CursorOnly.shows_cursor() && !VisualMode::CursorOnly.shows_border());
        assert!(!VisualMode::BorderOnly.shows_cursor() && VisualMode::BorderOnly.shows_border());
        assert!(!VisualMode::Off.shows_cursor() && !VisualMode::Off.shows_border());
    }

    #[test]
    fn env_overrides_and_json_roundtrip_work() {
        let mut prefs = ControlPreferences::default();
        let json = serde_json::to_string(&prefs).expect("serialize prefs");
        let parsed: ControlPreferences = serde_json::from_str(&json).expect("deserialize prefs");
        assert_eq!(parsed, prefs);

        let mut env = HashMap::new();
        env.insert("CUA_HUB_CONTROL_POLICY", "manual".to_string());
        env.insert("CUA_HUB_POINTER_MOTION", "instant".to_string());
        env.insert("CUA_HUB_VISUAL_CURSOR", "0".to_string());
        env.insert("CUA_HUB_AUTO_RESUME_MS", "999999".to_string());
        env.insert("CUA_HUB_AUTO_RELEASE", "true".to_string());

        apply_env_overrides(&mut prefs, |k| env.get(k).cloned());
        assert_eq!(prefs.policy, ControlPolicy::ManualSwitch);
        assert_eq!(prefs.motion, PointerMotion::Instant);
        assert!(!prefs.visual_cursor);
        assert_eq!(prefs.auto_resume_ms, 60_000);
        assert!(prefs.auto_release_after_action);
    }

    #[test]
    fn pointer_path_short_circuits_and_converges_cleanly() {
        let short = plan_pointer_path((100, 100), (101, 101), 140, 380);
        assert_eq!(short.points, vec![(101, 101)]);
        assert_eq!(short.step_delay_ms, 0);

        let long = plan_pointer_path((50, 80), (950, 680), 140, 380);
        assert!((6..=42).contains(&long.points.len()));
        assert!(long.step_delay_ms >= 4);
        assert_eq!(long.points.last().copied(), Some((950, 680)));

        // Eased trajectory monotonically reduces remaining Euclidean distance to target.
        let mut prev_dist = f64::MAX;
        for (px, py) in &long.points {
            let rem = (((950 - *px) as f64).powi(2) + ((680 - *py) as f64).powi(2)).sqrt();
            assert!(
                rem <= prev_dist + 2.0,
                "remaining distance should converge smoothly: prev={prev_dist} cur={rem}"
            );
            prev_dist = rem;
        }
    }

    #[test]
    fn linear_drag_path_stays_collinear_and_hits_exact_target() {
        let path = plan_linear_drag_path((100, 200), (500, 200), 140, 380);
        assert!(path.points.len() >= 6);
        assert_eq!(path.points.last().copied(), Some((500, 200)));
        for (x, y) in &path.points {
            assert_eq!(*y, 200, "horizontal drag must stay collinear");
            assert!((100..=500).contains(x));
        }
    }

    #[test]
    fn toggle_teach_mode_round_trips_with_isolated_prefs_path() {
        let _guard = TEST_CONTROL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join("cua-hub-test-control-prefs.json");
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        reset_for_tests();
        assert_eq!(current_prefs().motion, PointerMotion::Instant);

        let p1 = toggle_teach_mode();
        assert_eq!(p1.motion, PointerMotion::Smooth);
        assert!(p1.visual_cursor);

        let p2 = toggle_teach_mode();
        assert_eq!(p2.motion, PointerMotion::Instant);
        assert!(!p2.visual_cursor);

        reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn cross_process_disk_update_reloads_visual_mode_cleanly() {
        let _guard = TEST_CONTROL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join("cua-hub-test-cross-proc-prefs.json");
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        std::env::remove_var("CUA_HUB_VISUAL_MODE");
        reset_for_tests();

        let p0 = set_visual_mode(VisualMode::Ambient);
        assert_eq!(p0.visual_mode, VisualMode::Ambient);

        // Simulate another cua-hub process (the Tray owner) writing visual_mode = off.
        std::thread::sleep(Duration::from_millis(450));
        let mut external = p0;
        external.visual_mode = VisualMode::Off;
        external.visual_cursor = false;
        std::fs::write(&tmp, serde_json::to_string_pretty(&external).unwrap()).unwrap();

        let reloaded = current_prefs();
        assert_eq!(reloaded.visual_mode, VisualMode::Off);
        assert!(!reloaded.visual_cursor);

        reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn explicit_teach_choice_survives_instant_env_override() {
        let _guard = TEST_CONTROL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join("cua-hub-test-explicit-motion-env.json");
        let _ = std::fs::remove_file(&tmp);
        std::env::set_var("CUA_HUB_PREFS_PATH", &tmp);
        std::env::set_var("CUA_HUB_POINTER_MOTION", "instant");
        reset_for_tests();

        // Before any manual choice, startup/env default (`instant`) still applies.
        assert_eq!(current_prefs().motion, PointerMotion::Instant);
        assert!(!current_prefs().motion_manual);

        // Clicking [极速] -> teach mode must win over CUA_HUB_POINTER_MOTION=instant.
        let p1 = toggle_teach_mode();
        assert_eq!(p1.motion, PointerMotion::Smooth);
        assert!(p1.visual_cursor);
        assert!(p1.motion_manual);
        assert_eq!(current_prefs().motion, PointerMotion::Smooth);
        assert_eq!(current_motion(), PointerMotion::Smooth);
        assert!(visual_cursor_enabled());

        // Cross-process reload from disk must keep explicit motion as well.
        std::thread::sleep(Duration::from_millis(60));
        refresh_prefs_if_disk_changed();
        assert_eq!(current_prefs().motion, PointerMotion::Smooth);
        assert!(current_prefs().visual_cursor);

        // Toggling back to Instant persists and keeps visual_cursor=false.
        let p2 = toggle_teach_mode();
        assert_eq!(p2.motion, PointerMotion::Instant);
        assert!(!p2.visual_cursor);
        assert!(p2.motion_manual);
        assert_eq!(current_prefs().motion, PointerMotion::Instant);

        std::env::remove_var("CUA_HUB_POINTER_MOTION");
        reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
        let _ = std::fs::remove_file(&tmp);
    }
}
