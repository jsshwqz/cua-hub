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
    /// PID of the process that currently owns the shared human lease (0 = no owner recorded).
    /// Diagnostic only: it lets every process tell "the human locked the machine and is still
    /// running" apart from "the process that locked it is gone". It never auto-clears a lock.
    #[serde(default)]
    pub lease_owner_pid: u32,
    /// Start time (epoch ms) of the owner process, so a recycled PID is not mistaken for the owner.
    #[serde(default)]
    pub lease_owner_started_ms: u64,
    /// Last heartbeat (`takeover::now_ms` domain, not epoch ms on Windows) written by the owner.
    #[serde(default)]
    pub lease_heartbeat_ms: u64,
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
            lease_owner_pid: 0,
            lease_owner_started_ms: 0,
            lease_heartbeat_ms: 0,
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

/// Diagnosable I/O health of the shared `control_prefs.json` lease file.
///
/// The lease file is the only cross-process source of truth for "the human holds
/// the machine". Losing a write silently (Windows `MoveFileEx` refuses to replace a
/// file another process has open) or falling back to defaults on a failed read would
/// either drop a human lock or wrongly release one — both surfaced here instead.
#[derive(Clone, Debug, Default)]
pub struct PrefsIoDiag {
    /// Resolved lease file path (None when no config dir could be found).
    pub path: Option<PathBuf>,
    /// Last write failure (serialized/replace could not complete after every retry).
    pub last_write_error: Option<String>,
    /// How many replace attempts the last write needed (0 = first try succeeded).
    pub write_retries: u64,
    /// Last read failure that made this process keep its previous in-memory lease.
    pub last_read_error: Option<String>,
    /// Epoch ms of the last write that actually landed.
    pub last_good_write_ms: u64,
    /// Consecutive failed writes since the last success (a real cluster means the
    /// lease cannot converge across processes and must be reported to the operator).
    pub consecutive_write_failures: u64,
}

static PREFS_IO: Mutex<Option<PrefsIoDiag>> = Mutex::new(None);

fn record_prefs_io(f: impl FnOnce(&mut PrefsIoDiag)) {
    let mut guard = PREFS_IO.lock().unwrap_or_else(|p| p.into_inner());
    let diag = guard.get_or_insert_with(PrefsIoDiag::default);
    f(diag);
    diag.path = prefs_path();
}

/// Snapshot of lease-file I/O health for `pointer_control status` / diagnostics.
pub fn prefs_io_diag() -> PrefsIoDiag {
    let mut diag = {
        let guard = PREFS_IO.lock().unwrap_or_else(|p| p.into_inner());
        guard.clone().unwrap_or_default()
    };
    diag.path = prefs_path();
    diag
}

fn process_started_cell() -> &'static OnceLock<u64> {
    static S: OnceLock<u64> = OnceLock::new();
    &S
}

/// Start time (epoch ms) of this process, used as a lease-owner identity together with the PID
/// so a recycled PID from a later process is never mistaken for the original lock owner.
///
/// It must be the *real* creation time, not "when we first asked": the check compares it against
/// the live process creation time reported by the OS, and a process that acquires the lease hours
/// after it started would otherwise look like a different (dead) owner.
pub fn process_started_ms() -> u64 {
    *process_started_cell().get_or_init(|| {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::FILETIME;
            use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
            // 1601-01-01 -> 1970-01-01 in 100ns units.
            const FILETIME_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
            unsafe {
                let mut created = FILETIME::default();
                let mut exited = FILETIME::default();
                let mut kernel = FILETIME::default();
                let mut user = FILETIME::default();
                if GetProcessTimes(
                    GetCurrentProcess(),
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
                .is_ok()
                {
                    let ft = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
                    if ft > FILETIME_UNIX_EPOCH_100NS {
                        return (ft - FILETIME_UNIX_EPOCH_100NS) / 10_000;
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(ms) = linux_process_started_ms(std::process::id()) {
                return ms;
            }
        }
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

/// `/proc/stat` btime plus the `starttime` field of `/proc/<pid>/stat`, in epoch ms.
#[cfg(target_os = "linux")]
fn linux_process_started_ms(pid: u32) -> Option<u64> {
    let btime_line = std::fs::read_to_string("/proc/stat").ok()?;
    let btime_s: u64 = btime_line
        .lines()
        .find(|l| l.starts_with("btime "))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22 (1-based) is starttime in clock ticks; the command name may contain spaces and
    // is wrapped in parentheses, so count fields after the last ')'.
    let after_comm = stat.rsplit_once(')')?.1;
    let starttime_ticks: u64 = after_comm.split_whitespace().nth(19)?.parse().ok()?;
    let ticks_per_s: u64 = 100; // sysconf(_SC_CLK_TCK) is 100 on all Linux builds cua-hub targets
    Some(btime_s * 1000 + starttime_ticks.saturating_mul(1000) / ticks_per_s)
}

/// Reads and parses the persisted lease file. `None` means "no usable file right now"
/// (missing, unreadable, or torn/invalid JSON) — callers must then KEEP their previous
/// good in-memory lease instead of resetting to defaults, otherwise a transient read
/// failure would silently drop a human lock and let the agent steal control back.
/// Sanitizes persisted timestamps that belong to an earlier boot clock (or another OS clock).
///
/// On Windows `now_ms()` is `GetTickCount64()` (ms since boot), which resets to 0 on reboot,
/// while these three fields are persisted in `control_prefs.json`. A pre-reboot value that is
/// larger than the current uptime is therefore in the *future* and never expires naturally:
/// - `hotkey_dedupe_ms`: `now.saturating_sub(dedupe) < 350` stays true, swallowing every physical
///   hotkey press as a "duplicate" for hours after reboot.
/// - `handback_until_ms`: `now < grace_until` stays true, suppressing physical keyboard takeover
///   and manual mouse lock during a grace window that never ends.
/// - `last_human_ms`: `now.saturating_sub(last) == 0` prevents `auto_resume_if_idle` from ever
///   firing, and `last > disk.last_human_ms` blocks persisting a fresh local timestamp.
///
/// Pure integer comparison, no extra I/O, safe to call from `read_prefs_from_path`.
fn sanitize_persisted_clock_fields(prefs: &mut ControlPreferences) {
    let now = crate::takeover::now_ms();
    sanitize_persisted_clock_fields_at(prefs, now);
}

fn sanitize_persisted_clock_fields_at(prefs: &mut ControlPreferences, now: u64) {
    if prefs.last_human_ms > now {
        prefs.last_human_ms = 0;
    }
    if prefs.hotkey_dedupe_ms > now {
        prefs.hotkey_dedupe_ms = 0;
    }
    // Legitimate handback grace is ~1.5s; anything beyond 30s from now is a stale clock domain.
    if prefs.handback_until_ms > now.saturating_add(30_000) {
        prefs.handback_until_ms = 0;
    }
    if prefs.lease_heartbeat_ms > now {
        prefs.lease_heartbeat_ms = 0;
    }
}

pub fn read_prefs_from_path(path: &std::path::Path) -> Option<ControlPreferences> {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<ControlPreferences>(&raw) {
            Ok(mut prefs) => {
                prefs.auto_resume_ms = prefs.auto_resume_ms.clamp(200, 60_000);
                sanitize_persisted_clock_fields(&mut prefs);
                Some(prefs)
            }
            Err(e) => {
                record_prefs_io(|d| d.last_read_error = Some(format!("parse: {e}")));
                None
            }
        },
        Err(e) => {
            // A missing file is normal (first run / user deleted it) — not a lease read failure.
            if e.kind() != std::io::ErrorKind::NotFound {
                record_prefs_io(|d| d.last_read_error = Some(format!("read: {e}")));
            }
            None
        }
    }
}

/// Writes lease preferences to `path` with a bounded atomic-replace retry loop.
///
/// Windows `MoveFileEx(MOVEFILE_REPLACE_EXISTING)` fails with `ERROR_ACCESS_DENIED`
/// while another cua-hub process has the file briefly open for a read, and a lost
/// write means a human lock/state transition never reached the other processes.
/// We therefore retry the atomic replace, and as a last resort fall back to an
/// in-place rewrite (readers tolerate a torn file by keeping their last good lease).
pub fn write_prefs_to_path(
    path: &std::path::Path,
    prefs: &ControlPreferences,
) -> Result<u64, String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut text = serde_json::to_string_pretty(prefs).map_err(|e| format!("serialize: {e}"))?;
    text.push('\n');
    let mut last_err = String::new();
    for attempt in 0..6u64 {
        let tmp = path.with_extension(format!("json.tmp-{}-{attempt}", std::process::id()));
        match std::fs::write(&tmp, &text) {
            Ok(()) => match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(attempt),
                Err(e) => {
                    last_err = format!("replace: {e}");
                    let _ = std::fs::remove_file(&tmp);
                }
            },
            Err(e) => {
                last_err = format!("write: {e}");
                let _ = std::fs::remove_file(&tmp);
            }
        }
        std::thread::sleep(Duration::from_millis(12 * (attempt + 1)));
    }
    // Last resort: never drop a lease transition silently. A single in-place write can be
    // observed torn by a concurrent reader, but readers keep their last good lease and the
    // next mtime change re-reads it.
    if std::fs::write(path, &text).is_ok() {
        return Ok(6);
    }
    Err(last_err)
}

fn load_persisted_prefs() -> Option<ControlPreferences> {
    let path = prefs_path()?;
    // A parse failure right after startup is usually a concurrent replace in flight; retry
    // briefly instead of starting up with defaults (which would mean "no human lock").
    for attempt in 0..3 {
        if let Some(prefs) = read_prefs_from_path(&path) {
            return Some(prefs);
        }
        if !path.exists() {
            return None;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    None
}

fn load_persisted_prefs_or_default() -> ControlPreferences {
    load_persisted_prefs().unwrap_or_default()
}

fn save_persisted_prefs(prefs: &ControlPreferences) {
    let Some(path) = prefs_path() else {
        return;
    };
    match write_prefs_to_path(&path, prefs) {
        Ok(retries) => record_prefs_io(|d| {
            d.last_write_error = None;
            d.write_retries = retries;
            d.consecutive_write_failures = 0;
            d.last_good_write_ms = crate::takeover::now_ms();
        }),
        Err(err) => record_prefs_io(|d| {
            d.last_write_error = Some(err);
            d.consecutive_write_failures = d.consecutive_write_failures.saturating_add(1);
        }),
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
            match prefs_path() {
                Some(path) => {
                    if let Some(fresh) = read_prefs_from_path(&path) {
                        cache.prefs = fresh;
                    } else if !path.exists() {
                        // File genuinely removed: only then fall back to defaults. A file that
                        // exists but is momentarily unreadable/torn keeps the previous lease,
                        // so a transient read error can never release a human lock.
                        cache.prefs = ControlPreferences::default();
                    }
                }
                None => cache.prefs = ControlPreferences::default(),
            }
            cache.last_mtime = disk_mtime;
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
    if let Some(mut fresh) = prefs_path().and_then(|p| read_prefs_from_path(&p)) {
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
            prefs: load_persisted_prefs_or_default(),
            last_checked: Instant::now(),
            last_mtime: read_prefs_mtime(),
        });
        if cache.last_checked.elapsed() >= PREFS_RELOAD_INTERVAL {
            cache.last_checked = Instant::now();
            let disk_mtime = read_prefs_mtime();
            if disk_mtime != cache.last_mtime {
                // Keep the last good lease on a torn/unreadable file: resetting to defaults
                // here would silently clear a human `manual_hold` and let the agent grab
                // the desktop back (the exact failure takeover hardening must prevent).
                if let Some(fresh) = load_persisted_prefs() {
                    cache.prefs = fresh;
                }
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
            prefs: load_persisted_prefs_or_default(),
            last_checked: Instant::now(),
            last_mtime: read_prefs_mtime(),
        });
        // Refresh from disk first if another process modified prefs since our last read,
        // so mutating a few fields here does not clobber concurrent cross-process updates.
        let disk_mtime = read_prefs_mtime();
        if persist {
            // Unconditional fresh read on persisted writes eliminates same-timestamp clobber races.
            if let Some(fresh) = prefs_path().and_then(|p| read_prefs_from_path(&p)) {
                cache.prefs = fresh;
            }
            cache.last_mtime = disk_mtime;
        } else if disk_mtime != cache.last_mtime {
            if let Some(fresh) = load_persisted_prefs() {
                cache.prefs = fresh;
            }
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

    fn unique_prefs_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cua-hub-prefs-{tag}-{}-{}.json",
            std::process::id(),
            crate::takeover::now_ms()
        ))
    }

    #[test]
    fn cross_boot_clock_fields_from_previous_uptime_are_reset() {
        let mut p = ControlPreferences {
            last_human_ms: 30_149_062,
            hotkey_dedupe_ms: 29_960_062,
            handback_until_ms: 18_750_406,
            lease_heartbeat_ms: 29_000_000,
            ..ControlPreferences::default()
        };
        let now_after_reboot = 1_200_000u64;
        sanitize_persisted_clock_fields_at(&mut p, now_after_reboot);
        assert_eq!(
            p.last_human_ms, 0,
            "stale future last_human must not block auto-resume"
        );
        assert_eq!(
            p.hotkey_dedupe_ms, 0,
            "stale future dedupe must not swallow hotkeys"
        );
        assert_eq!(
            p.handback_until_ms, 0,
            "stale grace from old boot must be cleared"
        );
        assert_eq!(p.lease_heartbeat_ms, 0);

        // Same-boot normal values are untouched.
        p.last_human_ms = now_after_reboot - 10_000;
        p.hotkey_dedupe_ms = now_after_reboot - 500;
        p.handback_until_ms = now_after_reboot + 1_500;
        p.lease_heartbeat_ms = now_after_reboot - 1_000;
        sanitize_persisted_clock_fields_at(&mut p, now_after_reboot);
        assert_eq!(p.last_human_ms, now_after_reboot - 10_000);
        assert_eq!(p.hotkey_dedupe_ms, now_after_reboot - 500);
        assert_eq!(p.handback_until_ms, now_after_reboot + 1_500);
        assert_eq!(p.lease_heartbeat_ms, now_after_reboot - 1_000);
    }

    #[test]
    fn lease_file_write_round_trips_and_torn_json_reads_as_none() {
        let path = unique_prefs_path("roundtrip");
        let prefs = ControlPreferences {
            manual_hold: true,
            operator_hold: true,
            control_paused: true,
            lease_owner_pid: 4242,
            lease_owner_started_ms: 111,
            lease_heartbeat_ms: 222,
            ..Default::default()
        };
        let retries = write_prefs_to_path(&path, &prefs).expect("lease write must succeed");
        assert_eq!(retries, 0, "clean path must not need retries");
        let back = read_prefs_from_path(&path).expect("lease read-back must succeed");
        assert!(back.manual_hold, "human lock must survive the round trip");
        assert!(
            back.operator_hold,
            "operator lock must survive the round trip"
        );
        assert_eq!(back.lease_owner_pid, 4242);
        assert_eq!(back.lease_heartbeat_ms, 222);

        // A torn/partial file must be reported as "no usable lease" (None) so every caller
        // keeps its previous good state, and must never panic or silently mean defaults.
        std::fs::write(&path, "{\"manual_hold\": tru").unwrap();
        assert!(read_prefs_from_path(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn torn_or_unreadable_lease_file_never_releases_a_human_lock() {
        let _guard = TEST_CONTROL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let path = unique_prefs_path("torn-lease");
        std::env::set_var("CUA_HUB_PREFS_PATH", &path);
        let prefs = ControlPreferences {
            manual_hold: true,
            control_paused: true,
            lease_owner_pid: 999,
            ..Default::default()
        };
        write_prefs_to_path(&path, &prefs).unwrap();
        reset_for_tests();
        refresh_prefs_if_disk_changed();
        assert!(
            current_prefs().manual_hold,
            "a valid shared lease must load on first refresh"
        );

        // Simulate a concurrent writer that got torn: mtime changes, content is unusable.
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&path, "{\"manual_hold\": tru").unwrap();
        refresh_prefs_if_disk_changed();
        assert!(
            current_prefs().manual_hold,
            "an unreadable/torn lease must keep the last good human lock, never reset to defaults"
        );
        assert!(
            prefs_io_diag().last_read_error.is_some(),
            "read failure must be surfaced in the I/O diagnostics"
        );

        // Only a genuinely removed lease file resets to defaults.
        std::thread::sleep(Duration::from_millis(30));
        let _ = std::fs::remove_file(&path);
        refresh_prefs_if_disk_changed();
        assert!(!current_prefs().manual_hold);

        reset_for_tests();
        std::env::remove_var("CUA_HUB_PREFS_PATH");
    }

    #[test]
    fn lease_owner_identity_fields_default_to_no_owner() {
        let prefs = ControlPreferences::default();
        assert_eq!(prefs.lease_owner_pid, 0);
        assert_eq!(prefs.lease_owner_started_ms, 0);
        assert_eq!(prefs.lease_heartbeat_ms, 0);
        // Old lease files (written before these fields existed) must still parse.
        let legacy = "{\"policy\":\"manual\",\"manual_hold\":true}";
        let parsed: ControlPreferences = serde_json::from_str(legacy).expect("legacy lease parses");
        assert!(parsed.manual_hold);
        assert_eq!(parsed.lease_owner_pid, 0);
        assert!(process_started_ms() > 0);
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
