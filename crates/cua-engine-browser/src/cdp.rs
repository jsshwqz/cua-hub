//! Minimal Chrome DevTools Protocol client.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::telemetry::{
    format_ax_candidates_scoped, parse_devtools_active_port_contents, validate_browser_url,
    AxCandidate, BrowserStateChange, ConsoleEntry, EventBuffer, NetworkEntry, FIND_ELEMENT_DEEP_JS,
};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Park the real OS cursor on a **screen point in desktop-independent pixels
/// (DIP)**, pressing nothing.
///
/// The caller that owns the desktop input backend supplies this; the browser
/// engine deliberately does not link one, so the same engine still runs where
/// there is no pointer to move. DIP rather than raw pixels because the page only
/// ever speaks DIP — the multiply to physical pixels belongs with the OS scale,
/// which the desktop layer is the only party that knows. So although
/// [`cua_core::Point`] is documented as physical pixels, this argument is not.
pub type PointerMover = Arc<dyn Fn(cua_core::Point) -> Result<()> + Send + Sync + 'static>;

/// How long the cursor holds still on the target before the action fires. At
/// full speed a move-and-go is invisible to a human, which defeats the point.
const POINTER_DWELL: Duration = Duration::from_millis(300);

/// Window and page geometry as the page sees it, in DIP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct WindowGeometry {
    pub screen_x: f64,
    pub screen_y: f64,
    pub outer_w: f64,
    pub outer_h: f64,
    pub inner_w: f64,
    pub inner_h: f64,
    pub screen_w: f64,
    pub screen_h: f64,
    pub dpr: f64,
}

/// Map a viewport CSS-pixel point onto the screen.
///
/// The frame is split the usual way: everything the window is wider than the
/// viewport is one border on each side, and the vertical difference is that same
/// bottom border plus all of the browser chrome above. `zoom` is the page zoom,
/// so a page the user zoomed does not slide the cursor off the element it was
/// aiming at.
///
/// Returns `None` rather than a guess: a cursor parked on the wrong thing is
/// worse than no cursor at all.
fn viewport_to_screen(
    geo: &WindowGeometry,
    cx: f64,
    cy: f64,
    zoom: f64,
) -> Option<cua_core::Point> {
    if !(geo.inner_w > 0.0 && geo.inner_h > 0.0 && geo.dpr > 0.0 && zoom > 0.0) {
        return None;
    }
    let border_x = (geo.outer_w - geo.inner_w) / 2.0;
    let chrome_top = (geo.outer_h - geo.inner_h) - border_x;
    if border_x < 0.0 || chrome_top < 0.0 {
        return None;
    }
    let x = geo.screen_x + border_x + cx / zoom;
    let y = geo.screen_y + chrome_top + cy / zoom;
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    // Off every screen means the numbers stopped describing a window.
    if x < 0.0 || y < 0.0 || x >= geo.screen_w || y >= geo.screen_h {
        return None;
    }
    Some(cua_core::Point::new(x.round() as i32, y.round() as i32))
}

/// Why the cursor will not be moved for this action, if it will not be.
///
/// Separated from [`BrowserSession::indicate_cursor`] so the whole decision is
/// testable without a browser or a display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerSkip {
    /// No window on this screen to point at.
    Headless,
    /// The visibility gate could not give an element centre.
    NoCentre,
    /// The page's own geometry does not describe a place on any screen.
    Unmappable,
}

/// Decide where the cursor should sit, or why it will not move.
fn plan_pointer(
    headed: bool,
    cx: Option<f64>,
    cy: Option<f64>,
    geo: Option<&WindowGeometry>,
    zoom: f64,
) -> std::result::Result<cua_core::Point, PointerSkip> {
    if !headed {
        return Err(PointerSkip::Headless);
    }
    let (Some(cx), Some(cy)) = (cx, cy) else {
        return Err(PointerSkip::NoCentre);
    };
    let Some(geo) = geo else {
        return Err(PointerSkip::Unmappable);
    };
    viewport_to_screen(geo, cx, cy, zoom).ok_or(PointerSkip::Unmappable)
}

/// Put the cursor on the point and hold it there long enough to be noticed.
///
/// A mover that cannot move — no display, no permission, a rejected coordinate —
/// is logged and dropped. The action it was decorating still runs, which is the
/// whole reason the hint is allowed to exist.
/// Resolve the pointer dwell duration for CDP cursor hints.
/// Default (`Instant`) returns `Duration::ZERO` (0 ms) to avoid blocking every
/// browser click; setting `CUA_HUB_POINTER_MOTION=smooth` restores the 300 ms
/// teach-mode dwell.
pub(crate) fn pointer_dwell_duration() -> Duration {
    match std::env::var("CUA_HUB_POINTER_MOTION") {
        Ok(val)
            if matches!(
                val.trim().to_ascii_lowercase().as_str(),
                "smooth" | "teach" | "visible" | "glide"
            ) =>
        {
            POINTER_DWELL
        }
        _ => Duration::ZERO,
    }
}

async fn park_cursor(mover: &PointerMover, point: cua_core::Point) -> bool {
    if let Err(why) = mover(point) {
        tracing::warn!("pointer hint failed ({why}); acting anyway");
        return false;
    }
    let dwell = pointer_dwell_duration();
    if !dwell.is_zero() {
        tokio::time::sleep(dwell).await;
    }
    true
}

/// Transport strategy describing how [`launch`] acquires a Chromium session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BrowserTransport {
    /// Spawn Chrome/Edge with a fresh temporary profile destroyed on drop.
    Ephemeral,
    /// Spawn Chrome/Edge reusing `profile_dir` (`--disable-sync`), flushing
    /// cleanly without deleting user state on exit.
    Persistent { profile_dir: PathBuf },
    /// Attach to an already-running browser over HTTP `/json/version`,
    /// WebSocket URL, or `DevToolsActivePort` without owning its lifetime or
    /// closing pre-existing user tabs.
    CdpAttach { endpoint: String },
    /// Provision an ephemeral remote browser via a Steel-compatible HTTP API.
    SteelApi {
        api_url: String,
        api_key: Option<String>,
    },
}

impl BrowserTransport {
    /// Resolve transport uniformly from CLI flags or MCP tool arguments.
    pub fn from_options(
        mode: Option<&str>,
        profile_dir: Option<PathBuf>,
        cdp_url: Option<String>,
        steel_api: Option<String>,
        steel_api_key: Option<String>,
    ) -> Result<Option<Self>> {
        let env_steel_key = steel_api_key.or_else(|| std::env::var("STEEL_API_KEY").ok());
        match mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
            Some("ephemeral") => Ok(Some(Self::Ephemeral)),
            Some("persistent") => {
                let dir = profile_dir.ok_or_else(|| {
                    anyhow!("transport `persistent` requires `profile_dir` (--profile-dir)")
                })?;
                Ok(Some(Self::Persistent { profile_dir: dir }))
            }
            Some("cdp_attach") | Some("cdp") | Some("attach") => {
                let ep = cdp_url.ok_or_else(|| {
                    anyhow!("transport `cdp_attach` requires `cdp_url` (--cdp-url)")
                })?;
                Ok(Some(Self::CdpAttach { endpoint: ep }))
            }
            Some("steel_api") | Some("steel") => {
                let api = steel_api.ok_or_else(|| {
                    anyhow!("transport `steel_api` requires `steel_api` (--steel-api)")
                })?;
                Ok(Some(Self::SteelApi {
                    api_url: api,
                    api_key: env_steel_key,
                }))
            }
            Some(other) => bail!("unknown browser transport `{other}`"),
            None => {
                if let Some(ep) = cdp_url {
                    Ok(Some(Self::CdpAttach { endpoint: ep }))
                } else if let Some(api) = steel_api {
                    Ok(Some(Self::SteelApi {
                        api_url: api,
                        api_key: env_steel_key,
                    }))
                } else if let Some(dir) = profile_dir {
                    Ok(Some(Self::Persistent { profile_dir: dir }))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub headed: bool,
    pub start_url: Option<String>,
    pub window_size: (u32, u32),
    /// Optional explicit transport override. `None` preserves the isolated
    /// [`BrowserTransport::Ephemeral`] default.
    pub transport: Option<BrowserTransport>,
    /// Optional tab URL/title substring selector when attaching to an existing browser.
    pub target_query: Option<String>,
    /// Allow `file://`, `data:`, or `chrome://` URLs (`false` by default).
    pub allow_unsafe_schemes: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            headed: false,
            start_url: None,
            window_size: (1440, 900),
            transport: None,
            target_query: None,
            allow_unsafe_schemes: false,
        }
    }
}

pub struct BrowserSession {
    child: Option<Child>,
    profile_dir: Option<PathBuf>,
    /// True when `cua-hub` spawned the browser process; false when attached to
    /// an external browser or remote Steel session.
    owned: bool,
    /// True only for ephemeral profiles that should be recursively deleted on drop.
    delete_profile_on_drop: bool,
    ws: Ws,
    next_id: u64,
    pub port: u16,
    /// Target id of the page we are attached to.
    target_id: String,
    /// Flattened CDP session id returned by `Target.attachToTarget` when attached
    /// through a browser-level WebSocket endpoint.
    session_id: Option<String>,
    /// Tabs that already existed when attaching to a user's browser; never
    /// closed automatically on cleanup.
    user_tab_ids: Vec<String>,
    /// OOPIF child `(session_id, target_id)` pairs recorded via `Target.setAutoAttach`.
    child_sessions: Vec<(String, String)>,
    /// Ring-buffered CDP Runtime/Network events.
    events: EventBuffer,
    /// Allow unsafe URL schemes (`file:`, `data:`, `chrome:`) on navigate/new_tab.
    allow_unsafe_schemes: bool,
    /// Optional `(release_url, api_key)` for Steel-managed remote sessions.
    steel_release: Option<(String, Option<String>)>,
    /// Whether the browser has a window on screen for a cursor to follow.
    headed: bool,
    /// `devicePixelRatio` as it read while the page was certainly unzoomed. Page
    /// zoom is the current ratio divided by this; Chrome gives no direct readout.
    base_dpr: Option<f64>,
    pointer: Option<PointerMover>,
}

#[derive(Debug, Clone)]
pub struct TabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
}

fn should_teardown_profile(owned: bool, delete_profile: bool, profile_dir: Option<&Path>) -> bool {
    owned && delete_profile && profile_dir.is_some_and(|p| !p.as_os_str().is_empty())
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        if should_teardown_profile(
            self.owned,
            self.delete_profile_on_drop,
            self.profile_dir.as_deref(),
        ) {
            if let Some(dir) = self.profile_dir.as_deref() {
                teardown(self.child.as_mut(), dir);
            }
        } else if self.owned {
            if let Some(child) = self.child.as_mut() {
                // Owned persistent session: signal/terminate gently if still running,
                // never deleting `profile_dir`.
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// A browser process and profile directory that are not yet owned by a session.
///
/// `std::process::Child` does not kill on drop, so every error path after
/// `spawn` used to leave a live Chromium plus its profile directory behind — the
/// only cleanup lives in `BrowserSession::Drop`, which a failed launch never
/// reaches. Dropping this guard kills the process and deletes the directory;
/// [`PendingBrowser::commit`] hands both to the session and makes the guard inert.
struct PendingBrowser {
    child: Option<Child>,
    profile_dir: Option<PathBuf>,
    delete_profile: bool,
}

impl PendingBrowser {
    /// Take responsibility for an ephemeral profile directory that has no process yet.
    fn owns_dir(profile_dir: PathBuf) -> Self {
        Self {
            child: None,
            profile_dir: Some(profile_dir),
            delete_profile: true,
        }
    }

    /// Track a persistent user profile without ever deleting it on drop/failure.
    fn owns_persistent(profile_dir: PathBuf) -> Self {
        Self {
            child: None,
            profile_dir: Some(profile_dir),
            delete_profile: false,
        }
    }

    /// Adopt the spawned process, returning its pid for the error messages.
    fn attach(&mut self, child: Child) -> u32 {
        let pid = child.id();
        self.child = Some(child);
        pid
    }

    fn commit(&mut self) -> (Child, PathBuf) {
        (
            self.child.take().expect("committed once"),
            self.profile_dir.take().expect("committed once"),
        )
    }
}

impl Drop for PendingBrowser {
    fn drop(&mut self) {
        let mut child = self.child.take();
        match (self.profile_dir.take(), self.delete_profile) {
            (Some(dir), true) => teardown(child.as_mut(), &dir),
            _ => {
                // Either persistent profile (keep dir) or post-commit guard:
                // terminate/reap any lingering child without touching profile files.
                if let Some(child) = child.as_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
}

/// Kill a browser and delete its profile directory.
///
/// `Child::kill` is not enough. Measured on this machine (2026-10-24): Edge's
/// spawn target re-execs the real browser and exits, so the handle we own was
/// already dead while the browser root and seven children kept running with the
/// profile open — `kill` "succeeded", `remove_dir_all` failed, and both were
/// swallowed by `let _`. Anything still holding a profile directory we minted is
/// therefore swept by the `--user-data-dir` argument, which only we hand out.
fn teardown(child: Option<&mut Child>, profile_dir: &Path) {
    // Nothing could be holding the profile open if we never got a process, so
    // the sweep is only worth its cost when one existed.
    let had_process = child.is_some();
    if let Some(child) = child {
        let _ = child.kill();
        // Reap it: an unreaped child leaves a zombie on Unix, which is a
        // leak of a different kind but still a leak.
        let _ = child.wait();
    }
    let orphans = if had_process {
        pids_using_profile(profile_dir)
    } else {
        Vec::new()
    };
    if !orphans.is_empty() {
        tracing::warn!(
            pids = ?orphans,
            profile = %profile_dir.display(),
            "browser processes survived the child handle and still hold this profile"
        );
        for pid in orphans {
            kill_pid(pid);
        }
    }
    if !remove_profile_dir(profile_dir) {
        tracing::warn!(
            profile = %profile_dir.display(),
            "profile directory survived teardown and is left in the temp dir"
        );
    }
}

/// Pids of browser processes running with `profile_dir` as their user data dir.
fn pids_using_profile(profile_dir: &Path) -> Vec<u32> {
    let mut found = Vec::new();

    #[cfg(windows)]
    {
        // Single-quoted so the path's backslashes stay literal; a stray quote in
        // the path is doubled rather than interpolated.
        let literal = profile_dir.display().to_string().replace('\'', "''");
        let script = format!(
            "Get-CimInstance Win32_Process -Filter \
             \"Name='msedge.exe' OR Name='chrome.exe' OR Name='chromium.exe' OR Name='headless_shell.exe'\" | \
             Where-Object {{ $_.CommandLine -and $_.CommandLine.Contains('{literal}') }} | \
             ForEach-Object {{ $_.ProcessId }}"
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(out) = out {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let field = line.trim().trim_start_matches('\u{feff}');
                if let Ok(pid) = field.parse::<u32>() {
                    if pid != std::process::id() {
                        found.push(pid);
                    }
                }
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let needle = format!("--user-data-dir={}", profile_dir.display());
        let self_pid = std::process::id();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<u32>().ok())
                else {
                    continue;
                };
                if pid == self_pid {
                    continue;
                }
                let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                    continue;
                };
                // Arguments are NUL-separated, so this matches a whole flag
                // rather than a substring of some other option.
                if cmdline.split(|b| *b == 0).any(|a| a == needle.as_bytes()) {
                    found.push(pid);
                }
            }
        }
    }

    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    let _ = profile_dir;

    found
}

/// Force a process we do not own to exit.
fn kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    #[cfg(not(any(windows, unix)))]
    let _ = pid;
}

/// Delete the profile, giving Chromium a moment to release its file handles.
///
/// Returns whether the directory is actually gone; callers cannot pretend success
/// here, because a swallowed failure is what turned a cleanup bug into hundreds
/// of megabytes per run.
fn remove_profile_dir(dir: &Path) -> bool {
    for attempt in 0..12 {
        if !dir.exists() {
            return true;
        }
        let _ = std::fs::remove_dir_all(dir);
        if !dir.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(if attempt == 0 { 50 } else { 100 }));
    }
    !dir.exists()
}

fn find_browser() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("CUA_HUB_BROWSER") {
        let path = PathBuf::from(p);
        if is_launchable(&path) {
            return Some(path);
        }
        // Somebody set the variable on purpose; falling through to the generic
        // "no Chrome/Edge found" would hide the real cause -- a typo, a
        // directory, or a file without an execute bit.
        tracing::warn!(
            path = %path.display(),
            "CUA_HUB_BROWSER is set but is not a launchable executable; ignoring it"
        );
    }

    let candidates: Vec<PathBuf> = if cfg!(windows) {
        let pf = std::env::var("ProgramFiles").unwrap_or_default();
        let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        vec![
            format!("{pf86}\\Microsoft\\Edge\\Application\\msedge.exe").into(),
            format!("{pf}\\Google\\Chrome\\Application\\chrome.exe").into(),
            format!("{local}\\Google\\Chrome\\Application\\chrome.exe").into(),
            format!("{pf}\\Microsoft\\Edge\\Application\\msedge.exe").into(),
        ]
    } else {
        [
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    };

    let path = std::env::var_os("PATH").unwrap_or_default();
    candidates
        .into_iter()
        .find_map(|candidate| resolve_candidate(&candidate, &path))
}

/// Can we actually start this path? A directory is not a browser.
#[cfg(unix)]
fn is_launchable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_launchable(path: &Path) -> bool {
    path.is_file()
}

/// Find `candidate` the way a shell would.
///
/// The Linux candidates are bare names (`chromium`, `google-chrome`), and
/// `Path::exists()` resolves a bare name against the *current working directory*.
/// Measured by the issue #11 audit: with `/usr/bin/chromium` installed, launch
/// still answered "no Chrome/Edge found" unless `CUA_HUB_BROWSER` was set -- the
/// engine worked, discovery made it unusable out of the box.
fn resolve_candidate(candidate: &Path, path: &std::ffi::OsStr) -> Option<PathBuf> {
    if candidate.is_absolute() {
        if is_launchable(candidate) {
            return Some(candidate.to_path_buf());
        }
        return None;
    }
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            // An empty PATH entry is the current directory; that is exactly the
            // answer we are replacing.
            continue;
        }
        let hit = dir.join(candidate);
        if is_launchable(&hit) {
            return Some(hit);
        }
    }
    None
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Claim `dir` for exclusive use: `true` only when this call is what created it.
///
/// `create_dir_all` answers "yes" for a directory an earlier crashed launch left
/// behind, which is how a stale profile — cookies, tabs, history and all —
/// silently became the next run's supposedly isolated one.
fn claim_profile_dir(dir: &Path) -> Result<bool> {
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("create {}", dir.display())),
    }
}

/// Mint a profile directory that has never existed before, and own it.
///
/// The name used to be `cua-hub-browser-{pid}-{port}`, which is both guessable
/// and — worse — reusable. The counter plus sub-second clock make two calls in
/// the same process disagree even when the port is reused, and
/// [`claim_profile_dir`] refuses anything already on disk.
fn fresh_profile_dir() -> Result<PathBuf> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    for _ in 0..64 {
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        let dir = base.join(format!(
            "cua-hub-browser-{}-{}-{}",
            std::process::id(),
            n,
            nanos
        ));
        if claim_profile_dir(&dir)? {
            return Ok(dir);
        }
    }
    bail!("could not allocate a fresh browser profile directory")
}

/// Whether a process id is still live, straight from the OS.
///
/// An oracle independent of the `Child` handle: the handles under test are moved
/// into [`PendingBrowser`] and consumed by its `Drop`, so the only way to prove
/// cleanup is to ask the process table rather than the type system.
#[cfg(test)]
fn process_is_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let Ok(out) = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
        else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        // `INFO: No tasks are running which match the search criteria.` has no
        // bare pid field; the CSV row for a live process starts
        // "image.exe","<pid>",...
        text.split("\",\"")
            .nth(1)
            .map(|field| field.trim() == pid.to_string())
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// A leaf process that stays running for a minute, used to prove that cleanup
/// really kills instead of merely detaching. `ping`/`sleep` spawn no children, so
/// a surviving pid means the guard failed rather than an orphaned grandchild.
#[cfg(test)]
fn slow_child() -> Child {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("ping");
        c.args(["-n", "60", "127.0.0.1"]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sleep");
        c.arg("60");
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a slow child")
}

async fn wait_for_debugger(port: u16, attempts: u32) -> Result<()> {
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/json/version");
    for _ in 0..attempts {
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(125)).await;
    }
    bail!("browser devtools endpoint did not come up on port {port}")
}

async fn first_page_target(port: u16) -> Result<(String, String)> {
    let url = format!("http://127.0.0.1:{port}/json/list");
    let list: Value = reqwest::get(&url).await?.json().await?;
    list.as_array()
        .and_then(|pages| pages.iter().find(|p| p["type"] == "page"))
        .and_then(|p| {
            Some((
                p["id"].as_str()?.to_string(),
                p["webSocketDebuggerUrl"].as_str()?.to_string(),
            ))
        })
        .ok_or_else(|| anyhow!("no page target with a websocket URL"))
}

pub async fn launch(opts: LaunchOptions) -> Result<BrowserSession> {
    if let Some(start) = opts.start_url.as_deref() {
        validate_browser_url(start, opts.allow_unsafe_schemes)?;
    }
    // Keep the initial navigation in one place (`session.navigate` below) instead of
    // also passing `start_url` on the Chrome command line. Command-line loading raced
    // with a second `Page.navigate` from callers, doubling load time on slow pages and
    // dropping `CdpAttach`/`SteelApi` `start_url` support. `about:blank` boots instantly.
    let initial_url = opts
        .start_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut boot_opts = opts.clone();
    boot_opts.start_url = None;

    let session_result = match opts
        .transport
        .clone()
        .unwrap_or(BrowserTransport::Ephemeral)
    {
        BrowserTransport::CdpAttach { endpoint } => {
            BrowserSession::connect_cdp_transport(
                &endpoint,
                opts.target_query.as_deref(),
                opts.allow_unsafe_schemes,
            )
            .await
        }
        BrowserTransport::SteelApi { api_url, api_key } => {
            BrowserSession::connect_steel_api(
                &api_url,
                api_key.as_deref(),
                opts.target_query.as_deref(),
                opts.allow_unsafe_schemes,
            )
            .await
        }
        BrowserTransport::Ephemeral | BrowserTransport::Persistent { .. } => {
            let binary = find_browser().ok_or_else(|| {
                anyhow!("no Chrome/Edge found; set CUA_HUB_BROWSER to the executable path")
            })?;
            launch_with(&binary, boot_opts, 80).await
        }
    };

    let mut session = session_result?;
    if let Some(url) = initial_url.as_deref() {
        if let Err(e) = session.navigate(url).await {
            let _ = session.close().await;
            return Err(e).with_context(|| format!("open initial url `{url}`"));
        }
    }
    Ok(session)
}

/// Check whether a persistent Chromium `--user-data-dir` already holds an active `SingletonLock`.
fn ensure_persistent_profile_unlocked(profile_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(profile_dir)
        .with_context(|| format!("create persistent profile {}", profile_dir.display()))?;
    if profile_dir.join("SingletonLock").exists() || profile_dir.join("lockfile").exists() {
        let active_port = profile_dir.join("DevToolsActivePort");
        if active_port.exists() {
            bail!(
                "persistent profile {} is locked by another Chromium instance (found DevToolsActivePort; attach via `--cdp-url {}` instead)",
                profile_dir.display(),
                active_port.display()
            );
        }
        bail!(
            "persistent profile {} has an active lock (`SingletonLock`/`lockfile`); close the existing browser or use a different `--profile-dir`",
            profile_dir.display()
        );
    }
    Ok(())
}

/// Launch `binary` and wait up to `wait_attempts * 125ms` for its devtools port.
///
/// Split out from [`launch`] so the failure paths are reachable from a test with
/// a two-attempt budget instead of the ten-second production one.
async fn launch_with(
    binary: &Path,
    opts: LaunchOptions,
    wait_attempts: u32,
) -> Result<BrowserSession> {
    let start_url = "about:blank".to_string();
    validate_browser_url(&start_url, opts.allow_unsafe_schemes)?;

    let (profile_dir, delete_profile_on_drop, mut pending) = match &opts.transport {
        Some(BrowserTransport::Persistent { profile_dir }) => {
            ensure_persistent_profile_unlocked(profile_dir)?;
            (
                profile_dir.clone(),
                false,
                PendingBrowser::owns_persistent(profile_dir.clone()),
            )
        }
        _ => {
            let dir = fresh_profile_dir()?;
            (dir.clone(), true, PendingBrowser::owns_dir(dir))
        }
    };

    let port = free_port()?;

    let mut cmd = Command::new(binary);
    cmd.arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-background-networking")
        .arg("--disable-sync")
        .arg(format!(
            "--window-size={},{}",
            opts.window_size.0, opts.window_size.1
        ))
        .arg(start_url);
    if !opts.headed {
        cmd.arg("--headless=new").arg("--disable-gpu");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = cmd
        .spawn()
        .with_context(|| format!("failed to launch {}", binary.display()))?;
    // From here until the session exists, `pending` is the only owner of the
    // process and the directory; every `?` below unwinds through its Drop.
    let child_pid = pending.attach(child);

    wait_for_debugger(port, wait_attempts)
        .await
        .with_context(|| format!("debugger never came up for pid {child_pid}"))?;
    let (target_id, ws_url) = first_page_target(port)
        .await
        .with_context(|| format!("no page target for pid {child_pid}"))?;
    let (ws, _resp) = connect_async(&ws_url)
        .await
        .with_context(|| format!("failed to connect to {ws_url} (pid {child_pid})"))?;

    let (child, profile_dir) = pending.commit();
    let mut session = BrowserSession {
        child: Some(child),
        profile_dir: Some(profile_dir),
        owned: true,
        delete_profile_on_drop,
        ws,
        next_id: 1,
        port,
        target_id,
        session_id: None,
        user_tab_ids: Vec::new(),
        child_sessions: Vec::new(),
        events: EventBuffer::new(),
        allow_unsafe_schemes: opts.allow_unsafe_schemes,
        steel_release: None,
        headed: opts.headed,
        base_dpr: None,
        pointer: None,
    };
    let _ = session.enable_telemetry().await;
    if opts.headed {
        // Baseline the pixel ratio while the page is still certainly unzoomed, so a
        // later indication can tell page zoom apart from OS scaling. Best effort: no
        // baseline simply means "assume zoom 1".
        session.base_dpr = session.current_dpr().await;
    }
    Ok(session)
}

/// Shared element lookup piercing open shadow roots and same-origin iframes.
const FIND_ELEMENT_JS: &str = FIND_ELEMENT_DEEP_JS;

/// Read semantic `ElementState` fields directly from a DOM element `el`.
const READ_ELEMENT_STATE_JS: &str = r#"((el) => {
    if (!el) return { found: false };
    const tag = (el.tagName || '').toLowerCase();
    const isCheck = tag === 'input' && (el.type === 'checkbox' || el.type === 'radio');
    const isIframeEditor = tag === 'iframe' && el.contentDocument && el.contentDocument.body &&
        (el.contentDocument.body.isContentEditable || el.contentDocument.designMode === 'on' || el.contentDocument.body.getAttribute('contenteditable') === 'true');
    const isRich = el.isContentEditable || (el.getAttribute && el.getAttribute('contenteditable') === 'true') || isIframeEditor || (tag === 'body' && el.ownerDocument !== document) || tag === 'iframe';
    const kind = isRich ? 'contenteditable'
        : isCheck ? 'checkbox'
        : tag === 'textarea' ? 'textarea'
        : (('value' in el) && (tag === 'input' || tag === 'textarea' || 'form' in el)) ? 'input'
        : 'other';
    const num = (v) => (v === null || v === undefined) ? null : v;
    const aria = el.getAttribute ? el.getAttribute('aria-expanded') : null;

    // Layer 5: Generic active/selected component highlight classes
    const activeClasses = ['active', 'selected', 'checked', 'is-active', 'is-checked'];
    let customSelected = false;
    if (el.classList) {
        for (const c of activeClasses) {
            if (el.classList.contains(c)) { customSelected = true; break; }
        }
    }
    if (!customSelected && el.closest) {
        const parent = el.closest('li, label, div');
        if (parent && parent.classList) {
            for (const c of activeClasses) {
                if (parent.classList.contains(c)) { customSelected = true; break; }
            }
        }
    }
    const ariaChecked = el.getAttribute ? (el.getAttribute('aria-checked') === 'true' || el.getAttribute('aria-selected') === 'true') : false;

    const finalChecked = ('checked' in el && el.checked !== null && el.checked !== undefined)
        ? el.checked
        : (ariaChecked || customSelected ? true : null);

    const finalSelected = ('selected' in el && el.selected !== null && el.selected !== undefined)
        ? el.selected
        : (customSelected ? true : null);

    const textSource = (tag === 'iframe' && el.contentDocument && el.contentDocument.body) ? el.contentDocument.body : el;
    return {
        found: true,
        kind,
        checked: num(finalChecked),
        selected: num(finalSelected),
        expanded: num(aria === null ? null : aria === 'true'),
        disabled: num('disabled' in el ? el.disabled : null),
        value: num('value' in el ? String(el.value) : null),
        text: num(textSource.innerText ? String(textSource.innerText).trim() : (textSource.textContent ? String(textSource.textContent).trim() : null)),
    };
})"#;

/// Assign an input/textarea/select value through its native realm prototype setter so
/// React/Vue controlled inputs receive framework-visible `input`/`change` notifications,
/// then return the immediate readback string.
const SET_INPUT_VALUE_JS: &str = r#"((el, value) => {
    el.focus();
    const tag = (el.tagName || '').toLowerCase();
    const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
    const proto = tag === 'textarea' ? (win.HTMLTextAreaElement && win.HTMLTextAreaElement.prototype)
        : tag === 'select' ? (win.HTMLSelectElement && win.HTMLSelectElement.prototype)
        : tag === 'input' ? (win.HTMLInputElement && win.HTMLInputElement.prototype)
        : null;
    const desc = proto ? Object.getOwnPropertyDescriptor(proto, 'value') : null;
    if (desc && typeof desc.set === 'function') {
        desc.set.call(el, value);
    } else {
        el.value = value;
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return String(el.value);
})"#;

/// True only for genuine text/select value controls (excludes `<button>` and non-text
/// `<input>` types such as checkbox/radio/submit/file even though they have `.value`/`.form`).
const IS_WRITABLE_INPUT_JS: &str = r#"((el) => {
    const tag = (el.tagName || '').toLowerCase();
    if (tag === 'textarea' || tag === 'select') return true;
    if (tag === 'input') {
        const ty = (el.type || 'text').toLowerCase();
        return !['button', 'submit', 'reset', 'checkbox', 'radio', 'file', 'image', 'hidden'].includes(ty);
    }
    return false;
})"#;

/// Four-layer visibility verification with single-shot sticky/fixed header compensation.
///
/// Returns an object indicating success or failure code (HIDDEN_BY_CSS, ZERO_DIMENSION,
/// OFFSCREEN_UNSCROLLABLE, OCCLUDED_BY_FIXED_ELEMENT, POINTER_EVENTS_DISABLED) and occluder info.
const ENSURE_VISIBLE_AND_HIT_TEST_JS: &str = r#"((root, rawSel, allowRemediate) => {
    const raw = rawSel;
    const findEl = (r) => {
        try {
            const e = r.querySelector(raw);
            if (e) return e;
        } catch (err) {}
        for (const f of r.querySelectorAll('iframe')) {
            try { const d = f.contentDocument; if (d) { const g = findEl(d); if (g) return g; } } catch (err) {}
        }
        return null;
    };
    const collect = (r, out) => {
        try {
            out.push(...r.querySelectorAll('a,button,input,[role=button],[role=link],li,div,label'));
        } catch (err) {}
        for (const f of r.querySelectorAll('iframe')) {
            try { const d = f.contentDocument; if (d) collect(d, out); } catch (err) {}
        }
        return out;
    };
    let el = null;
    if (raw.startsWith('text=')) {
        const needle = raw.slice(5).toLowerCase();
        el = collect(document, []).find(e => ((e.innerText || e.value || e.getAttribute('aria-label') || '').toLowerCase().includes(needle))) || null;
    } else {
        el = findEl(document);
    }
    if (!el) return { ok: false, code: 'NOT_FOUND', remedy: 're_query_selector' };

    // Layer 2: CSS Render Tree
    const style = window.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || parseFloat(style.opacity) <= 0.05) {
        return { ok: false, code: 'HIDDEN_BY_CSS', remedy: 'expand_parent_or_check_visibility' };
    }
    if (style.pointerEvents === 'none') {
        return { ok: false, code: 'POINTER_EVENTS_DISABLED', remedy: 'target_interactive_parent_or_label' };
    }

    // Click proxy detection (label / inner input within custom containers)
    const proxy = el.querySelector ? (el.querySelector('input, label') || el) : el;
    const targetEl = proxy || el;

    // Action-internalized scroll
    if (el.ownerDocument !== document) {
        try {
            const host = el.ownerDocument.defaultView.frameElement;
            if (host) {
                host.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
            }
        } catch (e) {}
    }
    try {
        targetEl.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
    } catch (e) {
        targetEl.scrollIntoView(true);
    }

    // Layer 1: Geometry bounds
    let rect = targetEl.getBoundingClientRect();
    if (rect.width === 0 || rect.height === 0) {
        return { ok: false, code: 'ZERO_DIMENSION', remedy: 'wait_for_render_or_parent_expanded' };
    }

    const vw = window.innerWidth || document.documentElement.clientWidth;
    const vh = window.innerHeight || document.documentElement.clientHeight;

    const visibleWidth = Math.max(0, Math.min(rect.right, vw) - Math.max(rect.left, 0));
    const visibleHeight = Math.max(0, Math.min(rect.bottom, vh) - Math.max(rect.top, 0));
    const visibleRatio = (visibleWidth * visibleHeight) / (rect.width * rect.height);

    if (visibleRatio < 0.5) {
        return {
            ok: false,
            code: 'OFFSCREEN_UNSCROLLABLE',
            remedy: 'container_overflow_or_page_scrolled_to_edge',
            visible_ratio: visibleRatio
        };
    }

    // Layer 3: Hit-testing & single-shot sticky/fixed header compensation
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    let hit = document.elementFromPoint(cx, cy);

    const isHitTarget = (h) => {
        if (!h) return false;
        if (h === targetEl || targetEl.contains(h) || h === el || el.contains(h)) return true;
        if ((targetEl.tagName === 'LABEL' && h === targetEl.control) || (el.tagName === 'LABEL' && h === el.control)) return true;
        try {
            if (h.tagName === 'IFRAME' && (h.contentDocument === el.ownerDocument || h.contentDocument === targetEl.ownerDocument)) return true;
        } catch (e) {}
        return false;
    };

    if (hit && !isHitTarget(hit)) {
        const hitStyle = window.getComputedStyle(hit);
        const isFixed = hitStyle.position === 'fixed' || hitStyle.position === 'sticky';
        const hitRect = hit.getBoundingClientRect();

        if (allowRemediate && (isFixed || hitRect.top <= 10)) {
            const deltaY = Math.max(hitRect.bottom - rect.top + 24, 60);
            window.scrollBy(0, -Math.abs(deltaY));

            rect = targetEl.getBoundingClientRect();
            const ncx = rect.left + rect.width / 2;
            const ncy = rect.top + rect.height / 2;
            hit = document.elementFromPoint(ncx, ncy);
            if (hit && !isHitTarget(hit)) {
                return {
                    ok: false,
                    code: 'OCCLUDED_BY_FIXED_ELEMENT',
                    remedy: 'scroll_offset_adjustment_failed_dismiss_header_or_expand',
                    occluded_by: {
                        tag: hit.tagName,
                        id: hit.id || null,
                        class_name: hit.className || null,
                        height: hitRect.height
                    }
                };
            }
        } else if (isFixed) {
            return {
                ok: false,
                code: 'OCCLUDED_BY_FIXED_ELEMENT',
                remedy: 'dismiss_modal_or_overlay',
                occluded_by: {
                    tag: hit.tagName,
                    id: hit.id || null,
                    class_name: hit.className || null,
                    height: hitRect.height
                }
            };
        }
    }

    return {
        ok: true,
        cx: rect.left + rect.width / 2,
        cy: rect.top + rect.height / 2,
        visible_ratio: visibleRatio
    };
})"#;

/// Quality used only for the before/after comparison of a click. Cheap, and identical
/// on both sides so the bytes mean something.
const PIXEL_DIFF_QUALITY: u8 = 30;

fn build_cdp_message(id: u64, method: &str, params: Value, session_id: Option<&str>) -> Value {
    let mut msg = json!({ "id": id, "method": method, "params": params });
    if let Some(sid) = session_id {
        if !method.starts_with("Target.") && !method.starts_with("Browser.") {
            msg["sessionId"] = json!(sid);
        }
    }
    msg
}

async fn release_steel_session(url: &str, api_key: Option<&str>) {
    let mut req = reqwest::Client::new().post(url);
    if let Some(key) = api_key {
        req = req.bearer_auth(key).header("steel-api-key", key);
    }
    let _ = req.send().await;
}

impl BrowserSession {
    fn handle_incoming_event(&mut self, value: &Value) {
        if let Some((sid, tid)) = self.events.ingest_cdp_event(value) {
            if !self.child_sessions.iter().any(|(s, _)| s == &sid) {
                self.child_sessions.push((sid, tid));
            }
        }
        if value["method"].as_str() == Some("Target.detachedFromTarget") {
            if let Some(sid) = value["params"]["sessionId"].as_str() {
                self.child_sessions.retain(|(s, _)| s != sid);
            }
        }
    }

    async fn flush_pending_dialog_dismiss(&mut self) {
        if !self.events.take_pending_dialog_dismiss() {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let msg = build_cdp_message(
            id,
            "Page.handleJavaScriptDialog",
            json!({ "accept": false }),
            self.session_id.as_deref(),
        );
        let _ = self.ws.send(Message::Text(msg.to_string().into())).await;
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<Value> {
        let sid = self.session_id.clone();
        self.send_with_session(method, params, sid.as_deref()).await
    }

    async fn send_with_session(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = build_cdp_message(id, method, params, session_id);
        self.ws
            .send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| anyhow!("websocket send: {e}"))?;

        loop {
            let message = tokio::time::timeout(Duration::from_secs(30), self.ws.next())
                .await
                .map_err(|_| anyhow!("CDP timeout waiting for {method}"))?
                .ok_or_else(|| anyhow!("CDP socket closed during {method}"))?
                .map_err(|e| anyhow!("CDP socket error: {e}"))?;
            match message {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(&text)?;
                    if value["id"].as_u64() == Some(id) {
                        if let Some(err) = value.get("error") {
                            bail!("CDP {method} error: {err}");
                        }
                        return Ok(value["result"].clone());
                    }
                    self.handle_incoming_event(&value);
                    self.flush_pending_dialog_dismiss().await;
                }
                Message::Ping(payload) => {
                    let _ = self.ws.send(Message::Pong(payload)).await;
                }
                Message::Close(_) => bail!("CDP socket closed"),
                _ => {}
            }
        }
    }

    /// Enable Runtime/Network/Page telemetry events, tab discovery, and flattened OOPIF auto-attach.
    pub async fn enable_telemetry(&mut self) -> Result<()> {
        self.events.set_self_target_id(self.target_id.clone());
        let _ = self.send("Page.enable", json!({})).await;
        let _ = self.send("Runtime.enable", json!({})).await;
        let _ = self.send("Network.enable", json!({})).await;
        let _ = self
            .send("Target.setDiscoverTargets", json!({ "discover": true }))
            .await;
        self.events.enable_tab_change_tracking();
        let _ = self
            .send(
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": false,
                    "flatten": true
                }),
            )
            .await;
        Ok(())
    }

    /// Drain any queued CDP Runtime/Network/Page events already sitting on the WebSocket.
    pub async fn drain_events(&mut self) {
        for _ in 0..64 {
            match tokio::time::timeout(Duration::from_millis(10), self.ws.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        self.handle_incoming_event(&value);
                        self.flush_pending_dialog_dismiss().await;
                    }
                }
                Ok(Some(Ok(Message::Ping(payload)))) => {
                    let _ = self.ws.send(Message::Pong(payload)).await;
                }
                _ => break,
            }
        }
    }

    /// Drain buffered side-channel state changes (JS dialogs dismissed, new tabs opened,
    /// downloads started) observed since the previous call.
    pub fn take_state_changes(&mut self) -> Vec<BrowserStateChange> {
        self.events.take_state_changes()
    }

    /// Snapshot buffered console/exception entries from the last 3 navigations.
    pub fn console_logs(&self, limit: usize) -> Vec<ConsoleEntry> {
        self.events.console_logs(limit)
    }

    /// Snapshot buffered network request/response entries (sensitive headers redacted).
    pub fn network_logs(&self, limit: usize) -> Vec<NetworkEntry> {
        self.events.network_logs(limit)
    }

    /// Pre-existing user tab IDs captured when attaching to an external browser.
    pub fn user_tab_ids(&self) -> &[String] {
        &self.user_tab_ids
    }

    /// Gracefully close the session without deleting a persistent profile or
    /// terminating an attached user browser.
    pub async fn close(&mut self) -> Result<()> {
        if let Some((release_url, api_key)) = self.steel_release.take() {
            release_steel_session(&release_url, api_key.as_deref()).await;
            return Ok(());
        }
        if self.owned {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.send("Browser.close", json!({})),
            )
            .await;
            if let Some(child) = self.child.as_mut() {
                let deadline = std::time::Instant::now() + Duration::from_millis(1500);
                while std::time::Instant::now() < deadline {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        } else if !self.target_id.is_empty()
            && !self.user_tab_ids.iter().any(|id| id == &self.target_id)
        {
            // Close only a tab created by our automation; never close pre-existing user tabs.
            let tid = self.target_id.clone();
            let _ = self
                .send("Target.closeTarget", json!({ "targetId": tid }))
                .await;
        }
        Ok(())
    }

    pub async fn eval(&mut self, script: &str) -> Result<Value> {
        let result = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": script,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = result.get("exceptionDetails") {
            bail!("page script threw: {exc}");
        }
        Ok(result["result"]["value"].clone())
    }

    pub async fn navigate(&mut self, url: &str) -> Result<()> {
        validate_browser_url(url, self.allow_unsafe_schemes)?;
        self.events.advance_navigation();
        self.child_sessions.clear();
        self.send("Page.navigate", json!({ "url": url })).await?;
        self.wait_for_navigation_complete(url).await
    }

    /// Poll until the current tab finishes loading `target_url`, failing with a
    /// diagnosable network/proxy error (instead of an "unsafe scheme" error or an
    /// `about:blank` wipe) when Chrome lands on its internal `chrome-error://` page.
    async fn wait_for_navigation_complete(&mut self, target_url: &str) -> Result<()> {
        let started = std::time::Instant::now();
        let mut polls = 0u32;
        while started.elapsed() < Duration::from_secs(20) {
            let ready = self
                .eval("document.readyState")
                .await
                .unwrap_or_else(|_| json!("loading"));
            if ready == "complete" {
                let landed_url = self
                    .page_location()
                    .await
                    .map(|(u, _)| u)
                    .unwrap_or_default();
                if is_chrome_error_url(&landed_url) {
                    return Err(self.chrome_error_page_error(target_url).await);
                }
                // Ignore the initial `about:blank` `complete` state before a cross-document
                // navigation to a real URL has committed its document.
                if target_url.trim() != "about:blank"
                    && (landed_url.trim().is_empty() || landed_url.trim() == "about:blank")
                {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    continue;
                }
                self.wait_dom_settled(120).await;
                if let Ok((landed_url, _)) = self.page_location().await {
                    if !landed_url.is_empty() {
                        if is_chrome_error_url(&landed_url) {
                            return Err(self.chrome_error_page_error(target_url).await);
                        }
                        if let Err(e) = validate_browser_url(&landed_url, self.allow_unsafe_schemes)
                        {
                            let _ = self
                                .send("Page.navigate", json!({ "url": "about:blank" }))
                                .await;
                            bail!("blocked redirect target `{landed_url}`: {e}");
                        }
                    }
                }
                return Ok(());
            }
            let wait_ms = if polls < 5 {
                40
            } else if polls < 15 {
                80
            } else {
                150
            };
            polls += 1;
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        }
        if let Ok((landed_url, _)) = self.page_location().await {
            if is_chrome_error_url(&landed_url) {
                return Err(self.chrome_error_page_error(target_url).await);
            }
        }
        bail!("page did not finish loading within 20s: `{target_url}`")
    }

    async fn chrome_error_page_error(&mut self, target_url: &str) -> anyhow::Error {
        let code: String = self
            .eval("(() => { const el = document.querySelector('#error-code, .error-code'); return el ? String(el.textContent || '').trim() : ''; })()")
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let code = cua_core::security::sanitize_untrusted_line(code.trim());
        let detail = if code.is_empty() {
            String::new()
        } else {
            format!(" ({code})")
        };
        anyhow!(
            "page load failed for `{target_url}`: Chrome network error page (chrome-error://chromewebdata/){detail} — check network connectivity, proxy settings (HTTP_PROXY/HTTPS_PROXY), or target reachability (error page left open for inspection)"
        )
    }

    /// Wait briefly until DOM mutations settle (50ms quiet window + `requestAnimationFrame`),
    /// bounded by `max_ms` (clamped 40..=1000ms). Best-effort: never fails the caller if a
    /// navigation detaches the execution context mid-wait.
    pub async fn wait_dom_settled(&mut self, max_ms: u64) {
        let cap = max_ms.clamp(40, 1000);
        let expr = format!(
            r#"new Promise((resolve) => {{
                const deadline = setTimeout(() => finish(), {cap});
                let quiet = null;
                let obs = null;
                const finish = () => {{
                    clearTimeout(deadline);
                    if (quiet) clearTimeout(quiet);
                    if (obs) try {{ obs.disconnect(); }} catch (_) {{}}
                    requestAnimationFrame(() => resolve(true));
                }};
                const bump = () => {{
                    if (quiet) clearTimeout(quiet);
                    quiet = setTimeout(finish, 50);
                }};
                try {{
                    if (document.body) {{
                        obs = new MutationObserver(bump);
                        obs.observe(document.body, {{ childList: true, subtree: true, attributes: true }});
                    }}
                }} catch (_) {{}}
                bump();
            }})"#
        );
        let _ = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
            )
            .await;
    }

    /// Lightweight URL + title fetch without reading `innerText` or the accessibility tree.
    pub async fn page_location(&mut self) -> Result<(String, String)> {
        let value = self
            .eval("({ url: location.href, title: document.title })")
            .await?;
        Ok((
            cua_core::security::sanitize_untrusted_line(value["url"].as_str().unwrap_or_default()),
            cua_core::security::sanitize_untrusted_line(
                value["title"].as_str().unwrap_or_default(),
            ),
        ))
    }

    /// URL, title, visible text and a compact accessibility tree.
    pub async fn page_summary(&mut self) -> Result<PageSummary> {
        let value = self
            .eval(
                "({ url: location.href, title: document.title, \
                  text: (document.body ? document.body.innerText : '').slice(0, 3000) })",
            )
            .await?;
        let ax = self.ax_summary().await.unwrap_or_default();
        Ok(PageSummary {
            url: cua_core::security::sanitize_untrusted_line(
                value["url"].as_str().unwrap_or_default(),
            ),
            title: cua_core::security::sanitize_untrusted_line(
                value["title"].as_str().unwrap_or_default(),
            ),
            text: value["text"].as_str().unwrap_or_default().to_string(),
            ax,
        })
    }

    /// Collect both structured accessibility candidates and formatted ref-addressed lines
    /// in a single `Accessibility.getFullAXTree` pass. Passing `max_items == 0` or
    /// `max_bytes == 0` skips the AX tree fetch altogether.
    pub async fn ax_snapshot(
        &mut self,
        max_items: usize,
        max_bytes: usize,
    ) -> Result<(Vec<AxCandidate>, String)> {
        self.ax_snapshot_scoped(max_items, max_bytes, None, None)
            .await
    }

    /// Like [`Self::ax_snapshot`], optionally scoping the AX tree to the subtree rooted
    /// at `root_ref` (e.g. `f0-42`) and/or filtering nodes by semantic `query` tokens.
    pub async fn ax_snapshot_scoped(
        &mut self,
        max_items: usize,
        max_bytes: usize,
        root_ref: Option<&str>,
        query: Option<&str>,
    ) -> Result<(Vec<AxCandidate>, String)> {
        if max_items == 0 || max_bytes == 0 {
            return Ok((Vec::new(), String::new()));
        }
        let parsed_root = root_ref
            .and_then(strip_ax_ref)
            .filter(|s| !s.is_empty())
            .and_then(|r| {
                let (prefix, id_str) = r.split_once('-')?;
                let bid = id_str.parse::<i64>().ok()?;
                Some((prefix.to_string(), bid))
            });
        self.collect_ax_with_text(max_items, max_bytes, parsed_root.as_ref(), query)
            .await
    }

    /// Return structured compact accessibility candidates (`<frame>-<backendNodeId>`)
    /// across the main page and any auto-attached OOPIF child frames.
    pub async fn ax_candidates(&mut self, max_items: usize) -> Result<Vec<AxCandidate>> {
        let (cands, _) = self.ax_snapshot(max_items, 8_000).await?;
        Ok(cands)
    }

    async fn collect_ax_with_text(
        &mut self,
        max_items: usize,
        max_bytes: usize,
        root_scope: Option<&(String, i64)>,
        query: Option<&str>,
    ) -> Result<(Vec<AxCandidate>, String)> {
        let mut all_cands = Vec::new();
        let mut combined = String::new();

        let include_main = root_scope.is_none_or(|(p, _)| p == "f0");
        if include_main {
            let main = self.send("Accessibility.getFullAXTree", json!({})).await?;
            let main_nodes = main["nodes"].as_array().cloned().unwrap_or_default();
            let main_root = root_scope.and_then(|(p, bid)| (p == "f0").then_some(*bid));
            let (cands, text) = format_ax_candidates_scoped(
                &main_nodes,
                "f0",
                max_items,
                max_bytes,
                main_root,
                query,
            );
            all_cands.extend(cands);
            combined.push_str(&text);
        }

        let child_sessions = self.child_sessions.clone();
        for (idx, (child_sid, _tid)) in child_sessions.iter().enumerate() {
            if all_cands.len() >= max_items || combined.len() >= max_bytes {
                break;
            }
            let prefix = format!("f{}", idx + 1);
            if let Some((target_prefix, _)) = root_scope {
                if target_prefix != &prefix {
                    continue;
                }
            }
            if let Ok(sub) = self
                .send_with_session(
                    "Accessibility.getFullAXTree",
                    json!({}),
                    Some(child_sid.as_str()),
                )
                .await
            {
                let sub_nodes = sub["nodes"].as_array().cloned().unwrap_or_default();
                let sub_root = root_scope.and_then(|(p, bid)| (p == &prefix).then_some(*bid));
                let (cands, text) = format_ax_candidates_scoped(
                    &sub_nodes,
                    &prefix,
                    max_items.saturating_sub(all_cands.len()),
                    max_bytes.saturating_sub(combined.len()),
                    sub_root,
                    query,
                );
                all_cands.extend(cands);
                combined.push_str(&text);
            }
        }
        Ok((all_cands, combined))
    }

    /// Flatten the CDP accessibility tree into compact ref-addressed lines (`<frame>-<backendNodeId>`).
    pub async fn ax_summary(&mut self) -> Result<String> {
        let (_, text) = self.collect_ax_with_text(120, 5000, None, None).await?;
        Ok(text)
    }

    async fn call_fn_on(
        &mut self,
        object_id: &str,
        function_declaration: &str,
        session_id: Option<&str>,
    ) -> Result<Value> {
        let result = self
            .send_with_session(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": function_declaration,
                    "returnByValue": true
                }),
                session_id,
            )
            .await?;
        if let Some(exc) = result.get("exceptionDetails") {
            bail!("page script threw: {exc}");
        }
        Ok(result["result"]["value"].clone())
    }

    async fn read_object_state(
        &mut self,
        object_id: &str,
        session_id: Option<&str>,
    ) -> Result<ElementState> {
        let fn_decl = format!(
            "function() {{ const el = (this && this.nodeType === 3 && this.parentElement) ? this.parentElement : this; return ({READ_ELEMENT_STATE_JS})(el); }}"
        );
        let val = self.call_fn_on(object_id, &fn_decl, session_id).await?;
        serde_json::from_value::<ElementState>(val)
            .map_err(|e| anyhow!("unreadable element state: {e}"))
    }

    /// Click an accessibility candidate by its `<frame>-<backendNodeId>` ref and read back
    /// element state / URL changes before returning.
    pub async fn click_ref(&mut self, ref_id: &str) -> Result<String> {
        let (session_id, backend_node_id) = self.resolve_ref_target(ref_id)?;
        let resolved = self
            .send_with_session(
                "DOM.resolveNode",
                json!({ "backendNodeId": backend_node_id }),
                session_id.as_deref(),
            )
            .await?;
        let object_id = resolved["object"]["objectId"]
            .as_str()
            .ok_or_else(|| anyhow!("ref {ref_id} could not be resolved to a DOM node"))?
            .to_string();
        if self.headed && self.pointer.is_some() && !self.is_page_hidden().await {
            if let Ok(box_res) = self
                .send_with_session(
                    "DOM.getBoxModel",
                    json!({ "backendNodeId": backend_node_id }),
                    session_id.as_deref(),
                )
                .await
            {
                if let Some(quad) = box_res["model"]["content"].as_array() {
                    if quad.len() >= 6 {
                        let x0 = quad[0].as_f64().unwrap_or(0.0);
                        let y0 = quad[1].as_f64().unwrap_or(0.0);
                        let x2 = quad[4].as_f64().unwrap_or(x0);
                        let y2 = quad[5].as_f64().unwrap_or(y0);
                        self.indicate_cursor(Some((x0 + x2) / 2.0), Some((y0 + y2) / 2.0))
                            .await;
                    }
                }
            }
        }

        // Pre-click pixel baseline only needed when the element has no comparable state.
        let pre_state = self
            .read_object_state(&object_id, session_id.as_deref())
            .await
            .unwrap_or_default();
        let shot_before_ref = if pre_state.found && !pre_state.comparable() {
            self.screenshot_jpeg(PIXEL_DIFF_QUALITY)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        // One synchronous JS block in the element's own realm: observe -> click -> drain -> disconnect.
        let click_fn = format!(
            r#"function() {{
                const el = (this && this.nodeType === 3 && this.parentElement) ? this.parentElement : this;
                if (!el) return {{ status: 'NOT_FOUND' }};
                const read = {READ};
                const summarize = {SUMMARIZE};
                el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'instant' }});
                {SYNC_OBS}
                const before = read(el);
                const beforePage = {PAGE_SIG};
                el.click();
                const after = read(el);
                const afterPage = {PAGE_SIG};
                const stats = summarize(__cuaObs.takeRecords());
                __cuaObs.disconnect();
                return {{
                    status: 'OK',
                    before,
                    beforePage,
                    after,
                    afterPage,
                    stats,
                    connected: (el.isConnected !== false),
                }};
            }}"#,
            READ = READ_ELEMENT_STATE_JS,
            PAGE_SIG = PAGE_SIGNAL_JS,
            SUMMARIZE = SUMMARIZE_MUTATIONS_JS,
            SYNC_OBS = LOCAL_SYNC_OBS_JS,
        );

        let snap = self
            .call_fn_on(&object_id, &click_fn, session_id.as_deref())
            .await?;
        if snap["status"].as_str() != Some("OK") {
            return Ok("NOT_FOUND".to_string());
        }

        let before: ElementState =
            serde_json::from_value(snap["before"].clone()).unwrap_or_default();
        let after: ElementState = serde_json::from_value(snap["after"].clone()).unwrap_or_default();
        let before_page: PageSignal =
            serde_json::from_value(snap["beforePage"].clone()).unwrap_or_default();
        let after_page: PageSignal =
            serde_json::from_value(snap["afterPage"].clone()).unwrap_or_default();
        let sync_stats = DomMutationStats::from_value(&snap["stats"]);
        let connected = snap["connected"].as_bool().unwrap_or(true);
        let target_removed_sync = !connected || !after.found;

        self.resolve_click_verdict(ClickVerdictInput {
            probe: ClickProbe::RefObject {
                object_id: &object_id,
                session_id: session_id.as_deref(),
            },
            target_label: format!("ref {ref_id}"),
            before_el: before,
            before_page,
            after_sync_el: after,
            after_sync_page: after_page,
            sync_mutations: sync_stats,
            target_removed_sync,
            shot_before: shot_before_ref,
        })
        .await
    }

    /// Focus and type `text` into an accessibility candidate identified by `<frame>-<backendNodeId>`,
    /// reading back the resulting value/text before reporting verification. Refuses to overwrite
    /// `textContent` on non-editable elements.
    pub async fn type_ref(&mut self, ref_id: &str, text: &str) -> Result<String> {
        let (session_id, backend_node_id) = self.resolve_ref_target(ref_id)?;
        let resolved = self
            .send_with_session(
                "DOM.resolveNode",
                json!({ "backendNodeId": backend_node_id }),
                session_id.as_deref(),
            )
            .await?;
        let object_id = resolved["object"]["objectId"]
            .as_str()
            .ok_or_else(|| anyhow!("ref {ref_id} could not be resolved to a DOM node"))?
            .to_string();
        let before = self
            .read_object_state(&object_id, session_id.as_deref())
            .await?;
        if !before.found {
            bail!("ref {ref_id} could not be resolved to a DOM node");
        }
        let expected_chars = text.chars().count();

        if before.kind == "contenteditable" {
            let focus_fn = r#"function() {
                const target = (this && this.nodeType === 3 && this.parentElement) ? this.parentElement : this;
                if (!target) return false;
                let doc = target.ownerDocument || document;
                let win = doc.defaultView || window;
                let editBody = target;
                if ((target.tagName || '').toLowerCase() === 'iframe') {
                    try {
                        doc = target.contentDocument;
                        win = target.contentWindow;
                        editBody = doc.body;
                    } catch (e) {
                        return false;
                    }
                    target.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
                    target.focus();
                } else {
                    editBody.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
                }
                if (!editBody) return false;
                editBody.focus();
                const range = doc.createRange();
                range.selectNodeContents(editBody);
                range.collapse(false);
                const sel = win.getSelection();
                if (sel) {
                    sel.removeAllRanges();
                    sel.addRange(range);
                }
                const inDocActive = doc.activeElement === editBody || (editBody.contains && editBody.contains(doc.activeElement));
                const hasRange = sel ? sel.rangeCount > 0 : false;
                return inDocActive || hasRange;
            }"#;
            let focused = self
                .call_fn_on(&object_id, focus_fn, session_id.as_deref())
                .await?;
            if focused.as_bool() != Some(true) {
                return Err(anyhow!(
                    "FAILED: could not put the caret in the contenteditable ref {ref_id}; nothing was inserted"
                ));
            }
            self.send_with_session(
                "Input.insertText",
                json!({ "text": text }),
                session_id.as_deref(),
            )
            .await?;
            let mut after = self
                .read_object_state(&object_id, session_id.as_deref())
                .await?;
            if !insertion_ok(&before, &after, text) {
                for _ in 0..2 {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    after = self
                        .read_object_state(&object_id, session_id.as_deref())
                        .await?;
                    if insertion_ok(&before, &after, text) {
                        break;
                    }
                }
            }
            if insertion_ok(&before, &after, text) {
                return Ok(format!(
                    "inserted {expected_chars} chars into ref {ref_id} [verified: not empty, +{} chars, phrase present] content now {:?}",
                    after
                        .text
                        .as_ref()
                        .map(|t| t.chars().count())
                        .unwrap_or(0)
                        .saturating_sub(before.text.as_ref().map(|t| t.chars().count()).unwrap_or(0)),
                    after.text.as_deref().map(|t| truncate(t, 60))
                ));
            }
            return Err(anyhow!(
                "FAILED: insertText into the contenteditable ref {ref_id} did not take -- content reads {:?} (was {:?}), expected at least {expected_chars} new characters and the phrase to be present",
                after.text.as_deref().map(|t| truncate(t, 60)),
                before.text.as_deref().map(|t| truncate(t, 60)),
            ));
        }

        let val_json = serde_json::to_string(text)?;
        let write_fn = format!(
            r#"function() {{
                const el = (this && this.nodeType === 3 && this.parentElement) ? this.parentElement : this;
                if (!el) return {{ found: false }};
                if (!({IS_WRITABLE_INPUT_JS})(el)) {{
                    return {{ found: true, writable: false }};
                }}
                el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'instant' }});
                const readBack = ({SET_INPUT_VALUE_JS})(el, {val_json});
                return {{ found: true, writable: true, value: readBack }};
            }}"#
        );
        let written = self
            .call_fn_on(&object_id, &write_fn, session_id.as_deref())
            .await?;
        if written["writable"].as_bool() != Some(true) {
            return Err(anyhow!(
                "FAILED: target ref {ref_id} is neither an input/textarea nor contenteditable -- refusing to silently overwrite textContent; no text was entered"
            ));
        }

        let mut actual = written["value"].as_str().map(str::to_string);
        if judge_text_assignment(text, actual.as_deref()) != cua_core::Effect::Changed {
            for _ in 0..2 {
                tokio::time::sleep(Duration::from_millis(120)).await;
                let st = self
                    .read_object_state(&object_id, session_id.as_deref())
                    .await?;
                actual = st.value;
                if judge_text_assignment(text, actual.as_deref()) == cua_core::Effect::Changed {
                    break;
                }
            }
        }

        match judge_text_assignment(text, actual.as_deref()) {
            cua_core::Effect::Changed => Ok(format!(
                "typed {expected_chars} chars into ref {ref_id} [verified: value reads as sent]"
            )),
            cua_core::Effect::Unchanged => Err(anyhow!(
                "FAILED: ref {ref_id} reads {:?}, not {text:?} -- the text did not land, and this is not reported as a success",
                actual.as_deref().map(|v| truncate(v, 60))
            )),
            cua_core::Effect::Unverifiable => Err(anyhow!(
                "FAILED: target ref {ref_id} does not expose a verifiable value property; refusing to report success"
            )),
        }
    }

    fn resolve_ref_target(&self, ref_id: &str) -> Result<(Option<String>, i64)> {
        let trimmed = ref_id.trim();
        let (prefix, node_str) = trimmed.split_once('-').ok_or_else(|| {
            anyhow!("invalid ax ref `{ref_id}`: expected `<frame>-<backendNodeId>`")
        })?;
        let backend_node_id: i64 = node_str
            .parse()
            .map_err(|_| anyhow!("invalid backendNodeId in ref `{ref_id}`"))?;
        if prefix == "f0" {
            return Ok((self.session_id.clone(), backend_node_id));
        }
        let idx_str = prefix
            .strip_prefix('f')
            .ok_or_else(|| anyhow!("unknown frame prefix `{prefix}` in ref `{ref_id}`"))?;
        let one_based: usize = idx_str
            .parse()
            .map_err(|_| anyhow!("invalid frame index in ref `{ref_id}`"))?;
        let child_idx = one_based
            .checked_sub(1)
            .ok_or_else(|| anyhow!("invalid frame index 0 in ref `{ref_id}`"))?;
        let (child_sid, _) = self
            .child_sessions
            .get(child_idx)
            .ok_or_else(|| anyhow!("frame `{prefix}` is no longer attached"))?;
        Ok((Some(child_sid.clone()), backend_node_id))
    }

    /// Fill multiple form inputs in one round-trip, resolving either `<frame>-<backendNodeId>`
    /// refs or CSS/`text=` selectors.
    pub async fn fill_form(
        &mut self,
        fields: &[(String, String)],
        stop_on_error: bool,
    ) -> Vec<FormFieldResult> {
        let mut results = Vec::with_capacity(fields.len());
        for (target, value) in fields {
            let outcome = if let Some(ref_id) = strip_ax_ref(target) {
                self.type_ref(ref_id, value).await
            } else {
                self.type_text(target, value).await
            };
            match outcome {
                Ok(note) if note != "NOT_FOUND" => results.push(FormFieldResult {
                    target: target.clone(),
                    ok: true,
                    note,
                }),
                Ok(_) => {
                    results.push(FormFieldResult {
                        target: target.clone(),
                        ok: false,
                        note: "NOT_FOUND".into(),
                    });
                    if stop_on_error {
                        break;
                    }
                }
                Err(e) => {
                    results.push(FormFieldResult {
                        target: target.clone(),
                        ok: false,
                        note: e.to_string(),
                    });
                    if stop_on_error {
                        break;
                    }
                }
            }
        }
        results
    }

    /// Extract structured JSON (`tables`, `fields`, `links`, or `text`) from the
    /// current page in a single CDP evaluation without screenshots.
    pub async fn extract_structured(&mut self, req: &ExtractRequest) -> Result<Value> {
        let script = build_extract_js(req)?;
        self.eval(&script).await
    }

    /// Navigate and extract structured JSON across up to 8 URLs inside temporary
    /// tabs, waiting for each page to actually finish loading (and surfacing
    /// `chrome-error` load failures per URL), then closing only those temporary
    /// tabs and restoring the caller's original active tab.
    pub async fn batch_extract_urls(
        &mut self,
        urls: &[String],
        req: &ExtractRequest,
    ) -> Result<Vec<Value>> {
        if urls.is_empty() {
            bail!("`urls` must not be empty");
        }
        if urls.len() > 8 {
            bail!("`browser_batch_extract` supports at most 8 URLs per call");
        }
        for url in urls {
            validate_browser_url(url, self.allow_unsafe_schemes)?;
        }
        // Validate `req.mode` / `selectors` before opening any temporary tabs.
        let _ = build_extract_js(req)?;

        let original_target_id = self.target_id.clone();
        let mut out = Vec::with_capacity(urls.len());
        for url in urls {
            let opened = self.open_temp_blank_tab().await;
            let (temp_target_id, temp_ws_url) = match opened {
                Ok(v) => v,
                Err(e) => {
                    out.push(json!({ "url": url, "ok": false, "error": format!("{e:#}") }));
                    continue;
                }
            };

            let nav_result = async {
                self.ws = connect_async(&temp_ws_url)
                    .await
                    .context("connect to temporary batch tab")?
                    .0;
                self.target_id = temp_target_id.clone();
                self.session_id = None;
                self.child_sessions.clear();
                let _ = self.enable_telemetry().await;
                self.navigate(url).await?;
                self.extract_structured(req).await
            }
            .await;

            match nav_result {
                Ok(data) => out.push(json!({ "url": url, "ok": true, "data": data })),
                Err(e) => out.push(json!({ "url": url, "ok": false, "error": format!("{e:#}") })),
            }

            // Close this temporary target by id (never `switch_tab(0)`, which may
            // land on an unrelated tab).
            let _ = reqwest::get(format!(
                "http://127.0.0.1:{}/json/close/{temp_target_id}",
                self.port
            ))
            .await;
        }

        if !original_target_id.is_empty() {
            if let Err(e) = self.switch_to_target_id(&original_target_id).await {
                tracing::warn!(
                    target_id = %original_target_id,
                    error = %e,
                    "failed to restore original tab after batch extract"
                );
            }
        }
        Ok(out)
    }

    async fn open_temp_blank_tab(&self) -> Result<(String, String)> {
        let mut endpoint =
            reqwest::Url::parse(&format!("http://127.0.0.1:{}/json/new", self.port))?;
        endpoint.query_pairs_mut().append_pair("url", "about:blank");
        let value: Value = reqwest::Client::new()
            .put(endpoint)
            .send()
            .await?
            .json()
            .await?;
        let id = value["id"].as_str().unwrap_or_default().to_string();
        let ws_url = value["webSocketDebuggerUrl"]
            .as_str()
            .ok_or_else(|| anyhow!("temporary tab response has no websocket URL"))?
            .to_string();
        if id.is_empty() {
            bail!("temporary tab response has no target id");
        }
        Ok((id, ws_url))
    }

    pub async fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        let size = self.eval("({w: innerWidth, h: innerHeight})").await?;
        let x = size["w"].as_i64().unwrap_or(800) / 2;
        let y = size["h"].as_i64().unwrap_or(600) / 2;
        self.send(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": dx,
                "deltaY": dy
            }),
        )
        .await?;
        Ok(())
    }

    /// Poll until the selector exists (searching same-origin iframes too).
    pub async fn wait_for_selector(&mut self, selector: &str, timeout_ms: u64) -> Result<bool> {
        let sel = serde_json::to_string(selector)?;
        let script = format!(
            r#"(() => {{
                const sel = {sel};
                const deep = (root) => {{
                    if (root.querySelector(sel)) return true;
                    for (const f of root.querySelectorAll('iframe')) {{
                        try {{
                            const d = f.contentDocument;
                            if (d && deep(d)) return true;
                        }} catch (e) {{}}
                    }}
                    return false;
                }};
                return deep(document);
            }})()"#
        );
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms.max(200));
        loop {
            if self.eval(&script).await.unwrap_or(json!(false)) == json!(true) {
                return Ok(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    pub async fn list_tabs(&self) -> Result<Vec<TabInfo>> {
        let url = format!("http://127.0.0.1:{}/json/list", self.port);
        let list: Value = reqwest::get(&url).await?.json().await?;
        let mut tabs = Vec::new();
        for page in list.as_array().into_iter().flatten() {
            if page["type"] != "page" {
                continue;
            }
            tabs.push(TabInfo {
                id: page["id"].as_str().unwrap_or_default().to_string(),
                title: page["title"].as_str().unwrap_or_default().to_string(),
                url: page["url"].as_str().unwrap_or_default().to_string(),
            });
        }
        Ok(tabs)
    }

    pub async fn switch_tab(&mut self, index: usize) -> Result<()> {
        let tabs = self.list_tabs().await?;
        let tab = tabs
            .get(index)
            .ok_or_else(|| anyhow!("tab index {index} out of range ({} tabs)", tabs.len()))?;
        let target_id = tab.id.clone();
        self.switch_to_target_id(&target_id).await
    }

    async fn switch_to_target_id(&mut self, target_id: &str) -> Result<()> {
        let url = format!("http://127.0.0.1:{}/json/list", self.port);
        let list: Value = reqwest::get(&url).await?.json().await?;
        let ws_url = list
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["id"].as_str() == Some(target_id))
            .and_then(|p| p["webSocketDebuggerUrl"].as_str())
            .ok_or_else(|| {
                anyhow!("tab target `{target_id}` has no websocket URL (tab may be closed)")
            })?
            .to_string();
        self.ws = connect_async(&ws_url)
            .await
            .with_context(|| format!("switch to tab target {target_id}"))?
            .0;
        self.target_id = target_id.to_string();
        self.session_id = None;
        self.child_sessions.clear();
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    }

    pub async fn new_tab(&mut self, url: &str) -> Result<()> {
        validate_browser_url(url, self.allow_unsafe_schemes)?;
        let mut endpoint =
            reqwest::Url::parse(&format!("http://127.0.0.1:{}/json/new", self.port))?;
        endpoint.query_pairs_mut().append_pair("url", url);
        let value: Value = reqwest::Client::new()
            .put(endpoint)
            .send()
            .await?
            .json()
            .await?;
        let id = value["id"].as_str().unwrap_or_default().to_string();
        let ws_url = value["webSocketDebuggerUrl"]
            .as_str()
            .ok_or_else(|| anyhow!("new tab response has no websocket URL"))?
            .to_string();
        self.ws = connect_async(&ws_url).await?.0;
        self.target_id = id;
        self.session_id = None;
        self.child_sessions.clear();
        let _ = self.enable_telemetry().await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        Ok(())
    }

    pub async fn close_tab(&mut self, index: Option<usize>) -> Result<()> {
        let tabs = self.list_tabs().await?;
        let id = match index {
            Some(i) => tabs
                .get(i)
                .ok_or_else(|| anyhow!("tab index {i} out of range ({} tabs)", tabs.len()))?
                .id
                .clone(),
            None => self.target_id.clone(),
        };
        if index.is_none() && self.user_tab_ids.iter().any(|uid| uid == &id) {
            bail!(
                "refusing to close pre-existing user tab `{id}` automatically; pass an explicit tab index"
            );
        }
        if id == self.target_id {
            let resp =
                reqwest::get(format!("http://127.0.0.1:{}/json/close/{id}", self.port)).await?;
            if !resp.status().is_success() {
                bail!("close current tab: HTTP {}", resp.status());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let remaining = self.list_tabs().await?;
            if !remaining.is_empty() {
                self.switch_tab(0).await.ok();
            }
        } else {
            // Target.closeTarget works on page sessions in Chromium; fall back
            // to the HTTP endpoint if this build rejects it.
            if self
                .send("Target.closeTarget", json!({ "targetId": id }))
                .await
                .is_err()
            {
                let _ =
                    reqwest::get(format!("http://127.0.0.1:{}/json/close/{id}", self.port)).await?;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    }

    /// Ensure the element at `selector` is scrolled into view and visible through 4 layers
    /// of verification: geometry bounds, CSS visibility, hit-testing against occluders
    /// (with single-shot sticky/fixed header scrollBy offset remediation), and settling.
    pub async fn ensure_visible(
        &mut self,
        selector: &str,
        allow_remediation: bool,
    ) -> Result<ScrollVisibilityResult> {
        let script = format!(
            r#"(() => {{
                const rawSel = {sel};
                const allowRemediate = {allow};
                return ({ENSURE_VISIBLE_AND_HIT_TEST_JS})(document, rawSel, allowRemediate);
            }})()"#,
            sel = serde_json::to_string(selector)?,
            allow = allow_remediation,
            ENSURE_VISIBLE_AND_HIT_TEST_JS = ENSURE_VISIBLE_AND_HIT_TEST_JS,
        );
        let value = self.eval(&script).await?;
        serde_json::from_value::<ScrollVisibilityResult>(value)
            .map_err(|e| anyhow!("unreadable scroll visibility result: {e}"))
    }

    /// What the element at `selector` says about itself, or `found: false`.
    pub async fn read_state(&mut self, selector: &str) -> Result<ElementState> {
        let script = format!(
            r#"(() => {{
                const raw = {sel};
                const el = {FIND};
                return ({READ})(el);
            }})()"#,
            sel = serde_json::to_string(selector)?,
            FIND = FIND_ELEMENT_JS,
            READ = READ_ELEMENT_STATE_JS,
        );
        let value = self.eval(&script).await?;
        serde_json::from_value::<ElementState>(value)
            .map_err(|e| anyhow!("unreadable element state: {e}"))
    }

    pub async fn read_page_signal(&mut self) -> Result<PageSignal> {
        let v = self.eval(&expand_page_signal_js()).await?;
        serde_json::from_value::<PageSignal>(v).map_err(|e| anyhow!("unreadable page signal: {e}"))
    }

    async fn install_click_observer(&mut self, probe: &ClickProbe<'_>) -> Result<()> {
        match probe {
            ClickProbe::Selector(sel) => {
                let script = format!(
                    "(() => {{ const raw = {SEL}; const el = {FIND}; {HELPERS} __cuaInstallObs(); return true; }})()",
                    SEL = serde_json::to_string(sel)?,
                    FIND = FIND_ELEMENT_JS,
                    HELPERS = click_helpers_js(true)
                );
                self.eval(&script).await?;
                Ok(())
            }
            ClickProbe::RefObject {
                object_id,
                session_id,
            } => {
                let fn_decl = format!(
                    "function() {{ const el = (this && this.nodeType === 3 && this.parentElement) ? this.parentElement : this; {HELPERS} __cuaInstallObs(); return true; }}",
                    HELPERS = click_helpers_js(true)
                );
                let _ = self.call_fn_on(object_id, &fn_decl, *session_id).await?;
                Ok(())
            }
        }
    }

    async fn cleanup_click_observer(&mut self, probe: &ClickProbe<'_>) {
        match probe {
            ClickProbe::Selector(_) => {
                let script = format!(
                    "(() => {{ const el = null; {HELPERS} __cuaCleanupObs(); return true; }})()",
                    HELPERS = click_helpers_js(false)
                );
                let _ = self.eval(&script).await;
            }
            ClickProbe::RefObject {
                object_id,
                session_id,
            } => {
                let fn_decl = format!(
                    "function() {{ const el = this; {HELPERS} __cuaCleanupObs(); return true; }}",
                    HELPERS = click_helpers_js(true)
                );
                let _ = self.call_fn_on(object_id, &fn_decl, *session_id).await;
                let script = format!(
                    "(() => {{ const el = null; {HELPERS} __cuaCleanupObs(); return true; }})()",
                    HELPERS = click_helpers_js(false)
                );
                let _ = self.eval(&script).await;
            }
        }
    }

    /// Sample current element state, page signals, and pending observer records in one call.
    async fn sample_click_probe(
        &mut self,
        probe: &ClickProbe<'_>,
    ) -> Result<(ElementState, PageSignal, DomMutationStats, bool)> {
        let val = match probe {
            ClickProbe::Selector(sel) => {
                let script = format!(
                    r#"(() => {{
                        const raw = {SEL};
                        const el = {FIND};
                        {HELPERS}
                        return __cuaSample();
                    }})()"#,
                    SEL = serde_json::to_string(sel)?,
                    FIND = FIND_ELEMENT_JS,
                    HELPERS = click_helpers_js(true),
                );
                self.eval(&script).await?
            }
            ClickProbe::RefObject {
                object_id,
                session_id,
            } => {
                let fn_decl = format!(
                    r#"function() {{
                        const el = (this && this.nodeType === 3 && this.parentElement) ? this.parentElement : this;
                        {HELPERS}
                        return __cuaSample();
                    }}"#,
                    HELPERS = click_helpers_js(true),
                );
                self.call_fn_on(object_id, &fn_decl, *session_id).await?
            }
        };
        let st: ElementState = serde_json::from_value(val["st"].clone()).unwrap_or_default();
        let page: PageSignal = serde_json::from_value(val["page"].clone()).unwrap_or_default();
        let stats = DomMutationStats::from_value(&val["stats"]);
        let connected = val["connected"].as_bool().unwrap_or(false);
        let removed = !connected || !st.found;
        Ok((st, page, stats, removed))
    }

    /// Bounded async observation window shared by `click` and `click_ref` after the
    /// synchronous click block did not already yield an `effect=changed` verdict.
    async fn resolve_click_verdict(&mut self, input: ClickVerdictInput<'_>) -> Result<String> {
        let ClickVerdictInput {
            probe,
            target_label,
            before_el,
            before_page,
            after_sync_el,
            after_sync_page,
            sync_mutations,
            target_removed_sync,
            shot_before,
        } = input;
        let probe = &probe;
        let target_label = target_label.as_str();
        let before_el = &before_el;
        let before_page = &before_page;
        let shot_before = shot_before.as_slice();

        let mut after = after_sync_el;
        let mut after_page = after_sync_page;
        let mut target_removed = target_removed_sync || !after.found;
        let mut async_mutations = DomMutationStats::default();

        let judge = |after: &ElementState,
                     after_page: &PageSignal,
                     target_removed: bool,
                     async_mutations: DomMutationStats| {
            decide_click_effect(&ClickEvidence {
                before_el,
                after_el: after,
                target_removed,
                before_page,
                after_page,
                sync_mutations,
                async_mutations,
            })
        };

        let mut verdict = judge(&after, &after_page, target_removed, async_mutations);

        if verdict.0 != cua_core::Effect::Changed {
            self.install_click_observer(probe).await?;
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(120)).await;
                match self.sample_click_probe(probe).await {
                    Ok((el_state, page, stats, removed)) => {
                        after = el_state;
                        after_page = page;
                        async_mutations.accumulate(&stats);
                        target_removed = removed || !after.found;
                    }
                    Err(_) => {
                        // Target handle gone (e.g. its row was deleted): read page directly.
                        after_page = self
                            .read_page_signal()
                            .await
                            .unwrap_or_else(|_| after_page.clone());
                        after.found = false;
                        target_removed = true;
                    }
                }
                verdict = judge(&after, &after_page, target_removed, async_mutations);
                if verdict.0 == cua_core::Effect::Changed {
                    break;
                }
            }
            self.cleanup_click_observer(probe).await;
        }

        // Elements that publish no semantic state keep the original pixel-diff fallback
        // when DOM/URL signals stayed quiet (covers canvas / pure visual toggles).
        if verdict.0 == cua_core::Effect::Unchanged
            && !before_el.comparable()
            && !shot_before.is_empty()
        {
            let shot_after = self
                .screenshot_jpeg(PIXEL_DIFF_QUALITY)
                .await
                .unwrap_or_default();
            verdict = match judge_pixels(shot_before, &shot_after) {
                Some(cua_core::Effect::Changed) => (
                    cua_core::Effect::Changed,
                    "no state on this element; pixels changed in the viewport".to_string(),
                ),
                Some(_) => (
                    cua_core::Effect::Unchanged,
                    "no state on this element; pixels identical in the viewport".to_string(),
                ),
                None => (
                    cua_core::Effect::Unverifiable,
                    "this element publishes no state and the page could not be compared -- nothing here says the click did anything".to_string(),
                ),
            };
        }

        Ok(format!(
            "clicked {target_label} [effect={}] ({})",
            verdict.0.as_str(),
            verdict.1
        ))
    }

    /// Click the target and report **what it did**, never a bare `ok`.
    ///
    /// Automatically ensures target element is scrolled into view, resolves any
    /// sticky header occlusion via single-shot compensation, and supports click proxying.
    /// Arm the cursor hint: before each click or type, the real cursor is parked
    /// on the target so a human watching the screen can follow what is next.
    /// `None` leaves the session silent, which is the default.
    pub fn set_pointer_hint(&mut self, mover: Option<PointerMover>) {
        self.pointer = mover;
    }

    /// Best effort, and only ever a visual aid: no button is pressed, no focus is
    /// taken, nothing is read back, and every failure path ends in a log line
    /// rather than an error the action has to survive.
    /// Returns `true` when the active document is backgrounded/hidden (`document.hidden`),
    /// so we never hijack the user's cursor for an inactive tab.
    async fn is_page_hidden(&mut self) -> bool {
        self.eval("Boolean(document.hidden)")
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub(crate) async fn indicate_cursor(&mut self, cx: Option<f64>, cy: Option<f64>) {
        let Some(mover) = self.pointer.clone() else {
            return;
        };
        if self.headed && cx.is_some() && cy.is_some() && self.is_page_hidden().await {
            tracing::debug!("pointer hint skipped: active browser tab is hidden");
            return;
        }
        // Only ask the page where its window is when a move is even possible.
        let geo = if self.headed && cx.is_some() && cy.is_some() {
            self.window_geometry().await
        } else {
            None
        };
        let zoom = match (self.base_dpr.filter(|b| *b > 0.0), geo.as_ref()) {
            (Some(base), Some(g)) => g.dpr / base,
            _ => 1.0,
        };
        match plan_pointer(self.headed, cx, cy, geo.as_ref(), zoom) {
            Err(PointerSkip::Headless) => tracing::debug!(
                "pointer hint skipped: a headless browser has no cursor on screen to follow"
            ),
            Err(PointerSkip::NoCentre) => {
                tracing::debug!("pointer hint skipped: the visibility gate gave no element centre")
            }
            Err(PointerSkip::Unmappable) => tracing::warn!(
                "pointer hint skipped: this window's geometry does not map the target onto any screen"
            ),
            Ok(point) => {
                park_cursor(&mover, point).await;
            }
        }
    }

    /// `devicePixelRatio`, which is the OS scale multiplied by the page zoom.
    async fn current_dpr(&mut self) -> Option<f64> {
        self.eval("window.devicePixelRatio")
            .await
            .ok()?
            .as_f64()
            .filter(|d| *d > 0.0)
    }

    /// Where the window sits and how big its viewport is, in DIP.
    async fn window_geometry(&mut self) -> Option<WindowGeometry> {
        let js = r#"({
            screenX: window.screenX,
            screenY: window.screenY,
            outerW: window.outerWidth,
            outerH: window.outerHeight,
            innerW: window.innerWidth,
            innerH: window.innerHeight,
            screenW: (window.screen && window.screen.width) || 0,
            screenH: (window.screen && window.screen.height) || 0,
            dpr: window.devicePixelRatio
        })"#;
        let v = self.eval(js).await.ok()?;
        let get = |k: &str| v.get(k)?.as_f64();
        Some(WindowGeometry {
            screen_x: get("screenX")?,
            screen_y: get("screenY")?,
            outer_w: get("outerW")?,
            outer_h: get("outerH")?,
            inner_w: get("innerW")?,
            inner_h: get("innerH")?,
            screen_w: get("screenW")?,
            screen_h: get("screenH")?,
            dpr: get("dpr")?,
        })
    }

    async fn cached_selector_fallback(&mut self, selector: &str) -> Option<String> {
        let db = cua_core::state::global_db()?;
        let scope = self
            .eval("(() => location.origin + location.pathname)()")
            .await
            .ok()?
            .as_str()?
            .to_string();
        let hint = db.element_cache_get(&scope, selector).ok()??;
        (hint != selector).then_some(hint)
    }

    async fn record_unique_selector_hit(&mut self, selector: &str) {
        let Some(db) = cua_core::state::global_db() else {
            return;
        };
        let Ok(sel_json) = serde_json::to_string(selector) else {
            return;
        };
        let script = format!(
            r#"(() => {{
                const raw = {sel};
                const el = {FIND};
                if (!el) return null;
                const tag = (el.tagName || '').toLowerCase();
                let crossOrigin = false;
                try {{
                    if (tag === 'iframe') {{
                        crossOrigin = !el.contentDocument;
                    }} else if (el.ownerDocument !== document) {{
                        void el.ownerDocument.location.href;
                    }}
                }} catch (_) {{
                    crossOrigin = true;
                }}
                let matchCount = 1;
                if (!raw.startsWith('text=') && !raw.startsWith('//') && !raw.startsWith('xpath=')) {{
                    try {{
                        matchCount = document.querySelectorAll(raw).length;
                    }} catch (_) {{
                        matchCount = 1;
                    }}
                }}
                const hint = el.id ? ('#' + el.id)
                    : (el.getAttribute && el.getAttribute('data-testid'))
                        ? ('[data-testid="' + el.getAttribute('data-testid') + '"]')
                        : raw;
                return {{
                    url: location.origin + location.pathname,
                    tag,
                    crossOrigin,
                    matchCount,
                    hint,
                }};
            }})()"#,
            sel = sel_json,
            FIND = FIND_ELEMENT_JS,
        );
        if let Ok(val) = self.eval(&script).await {
            if let (Some(url), Some(tag), Some(cross_origin), Some(count), Some(hint)) = (
                val["url"].as_str(),
                val["tag"].as_str(),
                val["crossOrigin"].as_bool(),
                val["matchCount"].as_u64(),
                val["hint"].as_str(),
            ) {
                let _ = maybe_cache_selector_in_db(
                    db,
                    url,
                    selector,
                    hint,
                    tag,
                    cross_origin,
                    count as usize,
                );
            }
        }
    }

    pub async fn click(&mut self, selector: &str) -> Result<String> {
        let res = self.click_inner(selector).await?;
        if res == "NOT_FOUND" {
            if let Some(healed) = self.cached_selector_fallback(selector).await {
                let healed_res = self.click_inner(&healed).await?;
                if healed_res != "NOT_FOUND" {
                    return Ok(format!("{healed_res} [healed_from={selector}]"));
                }
            }
        }
        Ok(res)
    }

    async fn click_inner(&mut self, selector: &str) -> Result<String> {
        let before_pre = self.read_state(selector).await?;
        if !before_pre.found {
            return Ok("NOT_FOUND".into());
        }

        // Layer 1-4: Action-internalized scroll & visibility gate
        let vis = self.ensure_visible(selector, true).await?;
        if !vis.ok {
            if vis.code == "NOT_FOUND" {
                return Ok("NOT_FOUND".into());
            }
            if vis.code == "OCCLUDED_BY_FIXED_ELEMENT" {
                let occluder = vis
                    .occluded_by
                    .map(|o| format!("by <{}> id={:?} class={:?}", o.tag, o.id, o.class_name))
                    .unwrap_or_default();
                return Err(anyhow!(
                    "FAILED: could not scroll element into view (OCCLUDED_BY_FIXED_ELEMENT {occluder}): {}",
                    vis.remedy
                ));
            }
            return Err(anyhow!(
                "FAILED: could not scroll element into view ({}): {}",
                vis.code,
                vis.remedy
            ));
        }

        self.indicate_cursor(vis.cx, vis.cy).await;

        // Pixel screenshots are only kept for elements with no semantic state of their own.
        let shot_before = if before_pre.comparable() {
            Vec::new()
        } else {
            self.screenshot_jpeg(PIXEL_DIFF_QUALITY)
                .await
                .unwrap_or_default()
        };

        let want_cache = cua_core::state::global_db().is_some();
        // One synchronous JS block: read state -> observe -> click -> drain records -> disconnect.
        // JS run-to-completion guarantees no timer or microtask runs inside this block, so every
        // recorded mutation is a direct synchronous effect of this click.
        let script = format!(
            r#"(() => {{
                const raw = {sel};
                const el = ({FIND});
                if (!el) return {{ status: 'NOT_FOUND' }};
                const read = {READ};
                const summarize = {SUMMARIZE};
                let cacheMeta = null;
                if ({want_cache}) {{
                    const tag = (el.tagName || '').toLowerCase();
                    let crossOrigin = false;
                    try {{
                        if (tag === 'iframe') {{
                            crossOrigin = !el.contentDocument;
                        }} else if (el.ownerDocument !== document) {{
                            void el.ownerDocument.location.href;
                        }}
                    }} catch (_) {{
                        crossOrigin = true;
                    }}
                    let matchCount = 1;
                    if (!raw.startsWith('text=') && !raw.startsWith('//') && !raw.startsWith('xpath=')) {{
                        try {{
                            matchCount = document.querySelectorAll(raw).length;
                        }} catch (_) {{
                            matchCount = 1;
                        }}
                    }}
                    const hint = el.id ? ('#' + el.id)
                        : (el.getAttribute && el.getAttribute('data-testid'))
                            ? ('[data-testid="' + el.getAttribute('data-testid') + '"]')
                            : raw;
                    cacheMeta = {{
                        url: location.origin + location.pathname,
                        tag,
                        crossOrigin,
                        matchCount,
                        hint
                    }};
                }}
                {SYNC_OBS}
                const before = read(el);
                const beforePage = {PAGE_SIG};
                // Click proxy detection (label / inner input)
                const proxy = el.querySelector ? (el.querySelector('input, label') || el) : el;
                proxy.click();
                const after = read(el);
                const afterPage = {PAGE_SIG};
                const stats = summarize(__cuaObs.takeRecords());
                __cuaObs.disconnect();
                return {{
                    status: 'OK',
                    cache: cacheMeta,
                    before,
                    beforePage,
                    after,
                    afterPage,
                    stats,
                    connected: (el.isConnected !== false),
                }};
            }})()"#,
            sel = serde_json::to_string(selector)?,
            FIND = FIND_ELEMENT_JS,
            READ = READ_ELEMENT_STATE_JS,
            PAGE_SIG = PAGE_SIGNAL_JS,
            SUMMARIZE = SUMMARIZE_MUTATIONS_JS,
            SYNC_OBS = LOCAL_SYNC_OBS_JS,
            want_cache = want_cache,
        );
        let fired = self.eval(&script).await?;
        if fired.as_str() == Some("NOT_FOUND") || fired["status"].as_str() != Some("OK") {
            return Ok("NOT_FOUND".into());
        }

        if let (Some(db), Some(meta)) = (cua_core::state::global_db(), fired.get("cache")) {
            if !meta.is_null() {
                if let (Some(url), Some(tag), Some(cross_origin), Some(count), Some(hint)) = (
                    meta["url"].as_str(),
                    meta["tag"].as_str(),
                    meta["crossOrigin"].as_bool(),
                    meta["matchCount"].as_u64(),
                    meta["hint"].as_str(),
                ) {
                    let _ = maybe_cache_selector_in_db(
                        db,
                        url,
                        selector,
                        hint,
                        tag,
                        cross_origin,
                        count as usize,
                    );
                }
            }
        }

        let before: ElementState =
            serde_json::from_value(fired["before"].clone()).unwrap_or(before_pre);
        let after: ElementState =
            serde_json::from_value(fired["after"].clone()).unwrap_or_default();
        let before_page: PageSignal =
            serde_json::from_value(fired["beforePage"].clone()).unwrap_or_default();
        let after_page: PageSignal =
            serde_json::from_value(fired["afterPage"].clone()).unwrap_or_default();
        let sync_stats = DomMutationStats::from_value(&fired["stats"]);
        let connected = fired["connected"].as_bool().unwrap_or(true);
        let target_removed_sync = !connected || !after.found;

        self.resolve_click_verdict(ClickVerdictInput {
            probe: ClickProbe::Selector(selector),
            target_label: selector.to_string(),
            before_el: before,
            before_page,
            after_sync_el: after,
            after_sync_page: after_page,
            sync_mutations: sync_stats,
            target_removed_sync,
            shot_before,
        })
        .await
    }

    /// Place the caret at the **end** of a contenteditable or iframe body, with no selection range.
    ///
    /// Supports both `"replace"` (resetting content) and `"append"` (preserving existing content,
    /// collapsing to the document end) modes. Cross-iframe aware: automatically scrolls and focuses
    /// the host iframe before targeting the inner editable body using the inner document's own APIs.
    pub async fn focus_end_of_frame(&mut self, selector: &str, mode: &str) -> Result<bool> {
        let script = format!(
            r#"(() => {{
                const raw = {sel};
                const mode = {mode};
                const findEl = (r) => {{
                    try {{
                        const e = r.querySelector(raw);
                        if (e) return e;
                    }} catch (err) {{}}
                    for (const f of r.querySelectorAll('iframe')) {{
                        try {{ const d = f.contentDocument; if (d) {{ const g = findEl(d); if (g) return g; }} }} catch (err) {{}}
                    }}
                    return null;
                }};
                let target = findEl(document);
                if (!target) return false;

                let doc = document;
                let win = window;
                let editBody = target;

                if (target.tagName === 'IFRAME') {{
                    try {{
                        doc = target.contentDocument;
                        win = target.contentWindow;
                        editBody = doc.body;
                    }} catch (e) {{
                        return false;
                    }}
                    target.scrollIntoView({{ block: 'center' }});
                    target.focus();
                }} else {{
                    doc = target.ownerDocument || document;
                    win = doc.defaultView || window;
                    editBody = target;
                    try {{
                        const host = win.frameElement;
                        if (host) {{
                            host.scrollIntoView({{ block: 'center' }});
                            host.focus();
                        }}
                    }} catch (e) {{}}
                    target.scrollIntoView({{ block: 'center' }});
                }}

                if (!doc || !editBody) return false;
                win.focus();
                editBody.focus();

                if (mode === "replace") {{
                    editBody.innerHTML = '<p><br></p>';
                }}

                const range = doc.createRange();
                range.selectNodeContents(editBody);
                range.collapse(false);
                const sel = win.getSelection();
                sel.removeAllRanges();
                sel.addRange(range);

                const inDocActive = doc.activeElement === editBody || editBody.contains(doc.activeElement);
                const hasRange = sel.rangeCount > 0;
                return inDocActive || hasRange;
            }})()"#,
            sel = serde_json::to_string(selector)?,
            mode = serde_json::to_string(mode)?,
        );
        let focused = self.eval(&script).await?;
        Ok(focused.as_bool().unwrap_or(false))
    }

    /// Place the caret at the **end** of a contenteditable, appending to any existing text.
    pub async fn focus_end_of(&mut self, selector: &str) -> Result<bool> {
        self.focus_end_of_frame(selector, "append").await
    }

    /// `Input.insertText` -- the browser's own "type this here", dispatched as a real
    /// input event at the caret. It does not replace content and it does trigger the
    /// framework listeners that setting `.value` from script silently skips.
    pub async fn insert_text(&mut self, text: &str) -> Result<()> {
        self.send("Input.insertText", json!({ "text": text }))
            .await
            .map(|_| ())
    }

    /// Write text into a field and **read it back before believing it**.
    ///
    /// Automatically ensures target input/editor is scrolled into view and visible.
    /// Plain inputs dispatch input and change events for framework reactivity.
    /// Contenteditable / rich iframe editors focus the end and insert text safely (append mode).
    /// Non-contenteditable elements without a value property are rejected outright rather than
    /// silently overwriting textContent.
    pub async fn type_text(&mut self, selector: &str, text: &str) -> Result<String> {
        let res = self.type_text_inner(selector, text).await?;
        if res == "NOT_FOUND" {
            if let Some(healed) = self.cached_selector_fallback(selector).await {
                let healed_res = self.type_text_inner(&healed, text).await?;
                if healed_res != "NOT_FOUND" {
                    return Ok(format!("{healed_res} [healed_from={selector}]"));
                }
            }
        }
        Ok(res)
    }

    async fn type_text_inner(&mut self, selector: &str, text: &str) -> Result<String> {
        let before = self.read_state(selector).await?;
        if !before.found {
            return Ok("NOT_FOUND".into());
        }

        // Action-internalized scroll & visibility verification
        let vis = self.ensure_visible(selector, true).await?;
        if !vis.ok {
            if vis.code == "NOT_FOUND" {
                return Ok("NOT_FOUND".into());
            }
            if vis.code == "OCCLUDED_BY_FIXED_ELEMENT" {
                let occluder = vis
                    .occluded_by
                    .map(|o| format!("by <{}> id={:?} class={:?}", o.tag, o.id, o.class_name))
                    .unwrap_or_default();
                return Err(anyhow!(
                    "FAILED: could not scroll element into view (OCCLUDED_BY_FIXED_ELEMENT {occluder}): {}",
                    vis.remedy
                ));
            }
            return Err(anyhow!(
                "FAILED: could not scroll element into view ({}): {}",
                vis.code,
                vis.remedy
            ));
        }

        self.indicate_cursor(vis.cx, vis.cy).await;

        let rich = before.kind == "contenteditable";
        let expected_chars = text.chars().count();

        if rich {
            if !self.focus_end_of_frame(selector, "append").await? {
                return Err(anyhow!(
                    "FAILED: could not put the caret in the contenteditable {selector}; nothing was inserted"
                ));
            }
            self.insert_text(text).await?;
        } else {
            let script = format!(
                r#"(() => {{
                    const raw = {sel};
                    const el = {FIND};
                    if (!el) return {{ found: false }};
                    if (!({IS_WRITABLE})(el)) {{
                        return {{ found: true, writable: false }};
                    }}
                    ({SET_VAL})(el, {text});
                    return {{ found: true, writable: true }};
                }})()"#,
                sel = serde_json::to_string(selector)?,
                FIND = FIND_ELEMENT_JS,
                IS_WRITABLE = IS_WRITABLE_INPUT_JS,
                SET_VAL = SET_INPUT_VALUE_JS,
                text = serde_json::to_string(text)?,
            );
            let written = self.eval(&script).await?;
            if written["found"].as_bool() != Some(true) {
                return Ok("NOT_FOUND".into());
            }
            if written["writable"].as_bool() != Some(true) {
                return Err(anyhow!(
                    "FAILED: target element {selector} is neither an input/textarea nor contenteditable -- refusing to silently overwrite textContent; no text was entered"
                ));
            }
        }

        let mut after = self.read_state(selector).await?;
        let is_ok = |st: &ElementState| {
            if rich {
                insertion_ok(&before, st, text)
            } else {
                st.value.as_deref() == Some(text)
            }
        };
        if !is_ok(&after) {
            for _ in 0..2 {
                tokio::time::sleep(Duration::from_millis(120)).await;
                after = self.read_state(selector).await?;
                if is_ok(&after) {
                    break;
                }
            }
        }

        if rich {
            if insertion_ok(&before, &after, text) {
                self.record_unique_selector_hit(selector).await;
                return Ok(format!(
                    "inserted {expected_chars} chars into {selector} [verified: not empty, +{} chars, phrase present] content now {:?}",
                    after
                        .text
                        .as_ref()
                        .map(|t| t.chars().count())
                        .unwrap_or(0)
                        .saturating_sub(before.text.as_ref().map(|t| t.chars().count()).unwrap_or(0)),
                    after.text.as_deref().map(|t| truncate(t, 60))
                ));
            }
            return Err(anyhow!(
                "FAILED: insertText into the contenteditable {selector} did not take -- content reads {:?} (was {:?}), expected at least {expected_chars} new characters and the phrase to be present",
                after.text.as_deref().map(|t| truncate(t, 60)),
                before.text.as_deref().map(|t| truncate(t, 60)),
            ));
        }

        match judge_text_assignment(text, after.value.as_deref()) {
            cua_core::Effect::Changed => {
                self.record_unique_selector_hit(selector).await;
                Ok(format!(
                    "typed {expected_chars} chars into {selector} [verified: value reads as sent]"
                ))
            }
            cua_core::Effect::Unchanged => Err(anyhow!(
                "FAILED: {selector} reads {:?}, not {text:?} -- the text did not land, and this is not reported as a success",
                after.value.as_deref().map(|v| truncate(v, 60))
            )),
            cua_core::Effect::Unverifiable => Err(anyhow!(
                "FAILED: target element {selector} does not expose a verifiable value property; refusing to report success"
            )),
        }
    }

    /// Press a key using the CDP input domain (Enter, Tab, ...).
    pub async fn press_key(&mut self, key: &str) -> Result<()> {
        let (code, vk) = match key {
            "Enter" => ("Enter", 13),
            "Tab" => ("Tab", 9),
            "Escape" => ("Escape", 27),
            other => bail!("unsupported browser key: {other}"),
        };
        for event in ["keyDown", "keyUp"] {
            self.send(
                "Input.dispatchKeyEvent",
                json!({ "type": event, "key": key, "code": code, "windowsVirtualKeyCode": vk }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn screenshot_jpeg(&mut self, quality: u8) -> Result<Vec<u8>> {
        let result = self
            .send(
                "Page.captureScreenshot",
                json!({ "format": "jpeg", "quality": quality }),
            )
            .await?;
        let data = result["data"]
            .as_str()
            .ok_or_else(|| anyhow!("screenshot has no data"))?;
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .context("decode screenshot")
    }

    /// Connect via HTTP `/json/version` discovery, WebSocket URL (`ws://`/`wss://`),
    /// bare `host:port`, or a `DevToolsActivePort` file/directory path.
    pub async fn connect_cdp_transport(
        endpoint: &str,
        target_query: Option<&str>,
        allow_unsafe_schemes: bool,
    ) -> Result<Self> {
        let trimmed = endpoint.trim();
        let candidate_path = Path::new(trimmed);
        if candidate_path.is_file() {
            return Self::connect_from_devtools_active_port(candidate_path, target_query).await;
        }
        if candidate_path.is_dir() && candidate_path.join("DevToolsActivePort").is_file() {
            return Self::connect_from_devtools_active_port(
                &candidate_path.join("DevToolsActivePort"),
                target_query,
            )
            .await;
        }
        let ws_url = if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
            trimmed.to_string()
        } else {
            let base = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                trimmed.trim_end_matches('/').to_string()
            } else {
                format!("http://{}", trimmed.trim_end_matches('/'))
            };
            let version_url = format!("{base}/json/version");
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default();
            if let Ok(resp) = client.get(&version_url).send().await {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(ws) = v["webSocketDebuggerUrl"].as_str() {
                        ws.to_string()
                    } else {
                        let list: Value = client
                            .get(format!("{base}/json/list"))
                            .send()
                            .await?
                            .json()
                            .await?;
                        list.as_array()
                            .and_then(|arr| arr.iter().find(|p| p["type"] == "page"))
                            .and_then(|p| p["webSocketDebuggerUrl"].as_str())
                            .ok_or_else(|| anyhow!("no webSocketDebuggerUrl in /json/version or /json/list at {base}"))?
                            .to_string()
                    }
                } else {
                    bail!("invalid JSON returned by {version_url}");
                }
            } else {
                bail!("failed to reach CDP discovery endpoint {version_url}");
            }
        };
        let mut session = Self::connect_to_endpoint(&ws_url, target_query).await?;
        session.allow_unsafe_schemes = allow_unsafe_schemes;
        Ok(session)
    }

    /// Connect to a Steel-compatible remote browser session endpoint.
    pub async fn connect_steel_api(
        api_url: &str,
        api_key: Option<&str>,
        target_query: Option<&str>,
        allow_unsafe_schemes: bool,
    ) -> Result<Self> {
        let base = api_url.trim_end_matches('/');
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        let mut req = client.post(format!("{base}/v1/sessions")).json(&json!({}));
        if let Some(key) = api_key {
            req = req.bearer_auth(key).header("steel-api-key", key);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("create Steel browser session at {base}/v1/sessions"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("Steel session creation failed HTTP {status}: {text}");
        }
        let payload: Value = resp.json().await.context("parse Steel session response")?;
        let release_url = payload["id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(|id| format!("{base}/v1/sessions/{id}/release"));
        let ws_url = payload["websocketUrl"]
            .as_str()
            .or_else(|| payload["websocket_url"].as_str());
        let attached = match ws_url {
            Some(url) => Self::connect_to_endpoint(url, target_query).await,
            None => Err(anyhow!("Steel session response missing websocketUrl")),
        };
        let mut session = match attached {
            Ok(session) => session,
            Err(error) => {
                // Steel already allocated the session, but no caller can close it yet.
                if let Some(url) = release_url {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        release_steel_session(&url, api_key),
                    )
                    .await;
                }
                return Err(error);
            }
        };
        session.allow_unsafe_schemes = allow_unsafe_schemes;
        session.steel_release = release_url.map(|url| (url, api_key.map(str::to_string)));
        Ok(session)
    }

    /// Connect directly to an active browser instance using its WebSocket URL,
    /// recording pre-existing user tabs and selecting the page matching `target_query`.
    pub async fn connect_to_endpoint(ws_url: &str, target_query: Option<&str>) -> Result<Self> {
        let (ws, _) = connect_async(ws_url)
            .await
            .with_context(|| format!("failed to connect to {ws_url}"))?;
        let port = reqwest::Url::parse(ws_url)
            .ok()
            .and_then(|u| u.port())
            .unwrap_or(0);
        let mut session = Self {
            child: None,
            profile_dir: None,
            owned: false,
            delete_profile_on_drop: false,
            ws,
            next_id: 1,
            port,
            target_id: String::new(),
            session_id: None,
            user_tab_ids: Vec::new(),
            child_sessions: Vec::new(),
            events: EventBuffer::new(),
            allow_unsafe_schemes: false,
            steel_release: None,
            // Someone else's browser: we cannot tell whether it has a window on
            // this screen, so no cursor is moved here. Pointing at the wrong
            // thing is worse than pointing at nothing.
            headed: false,
            base_dpr: None,
            pointer: None,
        };

        let targets = session.send("Target.getTargets", json!({})).await?;
        let target_infos = targets["targetInfos"]
            .as_array()
            .ok_or_else(|| anyhow!("no targetInfos in Target.getTargets"))?;

        session.user_tab_ids = target_infos
            .iter()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["targetId"].as_str().map(str::to_string))
            .collect();

        let target = if let Some(query) = target_query {
            target_infos.iter().find(|t| {
                let url = t["url"].as_str().unwrap_or_default();
                let title = t["title"].as_str().unwrap_or_default();
                url.contains(query) || title.contains(query)
            })
        } else {
            target_infos.iter().find(|t| t["type"] == "page")
        }
        .ok_or_else(|| anyhow!("no matching page target found for query: {target_query:?}"))?;

        let target_id = target["targetId"]
            .as_str()
            .ok_or_else(|| anyhow!("target has no targetId"))?
            .to_string();
        session.target_id = target_id.clone();
        let attached = session
            .send(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        session.session_id = attached["sessionId"].as_str().map(str::to_string);
        let _ = session.enable_telemetry().await;
        Ok(session)
    }

    /// Read `DevToolsActivePort` (line 1 = port, line 2 = path), validate both,
    /// form the WebSocket URL, and attach via `Target.getTargets`.
    pub async fn connect_from_devtools_active_port(
        port_file_path: &Path,
        target_query: Option<&str>,
    ) -> Result<Self> {
        let content = std::fs::read_to_string(port_file_path)
            .with_context(|| format!("read port file: {}", port_file_path.display()))?;
        let (port, path) = parse_devtools_active_port_contents(&content)?;
        let ws_url = format!("ws://127.0.0.1:{port}{path}");
        Self::connect_to_endpoint(&ws_url, target_query).await
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OccluderInfo {
    pub tag: String,
    pub id: Option<String>,
    pub class_name: Option<String>,
    pub height: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScrollVisibilityResult {
    pub ok: bool,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub remedy: String,
    pub occluded_by: Option<OccluderInfo>,
    pub visible_ratio: Option<f64>,
    pub cx: Option<f64>,
    pub cy: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PageSummary {
    pub url: String,
    pub title: String,
    pub text: String,
    /// Flattened accessibility tree (role: name per line).
    pub ax: String,
}

/// The semantic state a page element publishes about itself.
///
/// This is what a click is checked against. A checkbox knows it got checked, an
/// option knows it got selected, a field knows its value; a `<div>` styled to look
/// like a button knows nothing, and that case is answered `unverifiable` rather
/// than with an `ok` nobody earned.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElementState {
    pub found: bool,
    /// `checkbox` / `input` / `textarea` / `contenteditable` / `other`.
    pub kind: String,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub disabled: Option<bool>,
    pub value: Option<String>,
    pub text: Option<String>,
}

impl ElementState {
    /// Did the element tell us anything an action could have moved?
    pub fn comparable(&self) -> bool {
        self.found
            && (self.checked.is_some()
                || self.selected.is_some()
                || self.expanded.is_some()
                || self.disabled.is_some()
                || self.value.is_some())
    }

    /// A short human-readable rendering, for the note the model reads back.
    pub fn fields(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(c) = self.checked {
            out.push(format!("checked={c}"));
        }
        if let Some(s) = self.selected {
            out.push(format!("selected={s}"));
        }
        if let Some(e) = self.expanded {
            out.push(format!("expanded={e}"));
        }
        if let Some(d) = self.disabled {
            out.push(format!("disabled={d}"));
        }
        if let Some(v) = &self.value {
            out.push(format!("value={}", truncate(v, 40)));
        }
        out
    }

    /// Only the fields that moved, as `name before->after`.
    ///
    /// The note is what the model reads next turn; a wall of unchanged fields buries
    /// the one thing that happened, and an `unchanged` verdict should not pretend to
    /// have found differences.
    pub fn moved_fields(&self, after: &ElementState) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |name: &str, before: Option<bool>, after_v: Option<bool>| {
            if before != after_v {
                out.push(format!("{name} {:?}->{:?}", before, after_v));
            }
        };
        push("checked", self.checked, after.checked);
        push("selected", self.selected, after.selected);
        push("expanded", self.expanded, after.expanded);
        push("disabled", self.disabled, after.disabled);
        if self.value != after.value {
            let short =
                |v: &Option<String>| v.as_deref().map(|s| truncate(s, 40)).unwrap_or_default();
            out.push(format!(
                "value {:?}->{:?}",
                short(&self.value),
                short(&after.value)
            ));
        }
        out
    }
}

/// Compare two readings of the same element.
///
/// `None` means neither side said anything, which is not a verdict: the caller falls
/// back to pixels and, failing that, reports `unverifiable`. A field that appeared on
/// one side only counts as a move -- `checked` flipping from absent to present is
/// exactly what a checkbox click is supposed to do.
/// Lightweight page-level snapshot captured alongside element state during a click.
/// Covers signals a button itself cannot publish (URL route, title, DOM element
/// count, visible dialogs, and a hash of visible text).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageSignal {
    pub href: String,
    pub title: String,
    pub el_count: usize,
    pub dialogs: usize,
    pub text_hash: u32,
    pub text_len: usize,
}

/// Counts of DOM mutation records observed during one sampling interval.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DomMutationStats {
    pub count: usize,
    pub el_added: usize,
    pub el_removed: usize,
    pub char_data: usize,
}

impl DomMutationStats {
    fn accumulate(&mut self, other: &DomMutationStats) {
        self.count += other.count;
        self.el_added += other.el_added;
        self.el_removed += other.el_removed;
        self.char_data += other.char_data;
    }

    fn from_value(v: &Value) -> Self {
        Self {
            count: v["count"].as_u64().unwrap_or(0) as usize,
            el_added: v["el_added"].as_u64().unwrap_or(0) as usize,
            el_removed: v["el_removed"].as_u64().unwrap_or(0) as usize,
            char_data: v["char_data"].as_u64().unwrap_or(0) as usize,
        }
    }
}

/// Evidence gathered for one click from both the target control and its surrounding page.
pub struct ClickEvidence<'a> {
    pub before_el: &'a ElementState,
    pub after_el: &'a ElementState,
    pub target_removed: bool,
    pub before_page: &'a PageSignal,
    pub after_page: &'a PageSignal,
    pub sync_mutations: DomMutationStats,
    pub async_mutations: DomMutationStats,
}

/// Judge a click from four evidence tiers.
///
/// Previously `browser_click` only compared 5 fields on the clicked element itself
/// (`checked/selected/expanded/disabled/value`) and returned `[effect=unchanged]` as
/// soon as those were equal. Ordinary `<button>` controls have `disabled=Some(false)`
/// (so they count as "comparable") yet almost never change their own attributes when
/// a click updates a table, opens a dialog, or performs an SPA route change (a nav
/// button stays mounted). Downstream this false `unchanged` aborts `run_chain` when
/// `stop_on_unchanged=true`, trips `run_flow` fallback after 2 steps, fails audits,
/// and provokes models to re-click blindly.
///
/// Four tiers, matching `Effect`'s contract (`unchanged` = *every* readable state
/// identical; `unverifiable` = too little readable to claim either way):
/// 1. Target control's own semantic state moved (`checked`/`value`/`expanded`/...).
/// 2. Unambiguous click-attributable change:
///    - URL changed (SPA `pushState` / navigation, even if the button persists);
///    - target element removed from DOM (e.g. clicking a row's "delete" button);
///    - DOM mutations inside the **synchronous JS block** of `el.click()` — JS
///      run-to-completion guarantees no timer/animation callback can interleave, so
///      even a pure text update like `out.textContent = 'OK'` is 100% caused by click;
///    - HTML element nodes added/removed (`nodeType === 1`, not text nodes) or
///      element/dialog count or title changed in the bounded async window — covers
///      popups, list loads and async renders without being fooled by text clocks.
/// 3. Only text/attribute movement during the async window (could be async feedback or
///    a background timer) -> `Effect::Unverifiable` with an explicit instruction to
///    inspect via `browser_state` before retrying. Neither `changed` nor `unchanged`.
/// 4. Nothing moved anywhere -> `Effect::Unchanged`.
pub fn decide_click_effect(ev: &ClickEvidence<'_>) -> (cua_core::Effect, String) {
    use cua_core::Effect;

    if judge_element_states(Some(ev.before_el), Some(ev.after_el)) == Some(Effect::Changed) {
        let moved = ev.before_el.moved_fields(ev.after_el);
        let reading = if moved.is_empty() {
            ev.after_el.fields().join(",")
        } else {
            moved.join(",")
        };
        return (Effect::Changed, reading);
    }

    if !ev.before_page.href.is_empty() && ev.before_page.href != ev.after_page.href {
        return (
            Effect::Changed,
            format!(
                "url navigated ({} -> {})",
                ev.before_page.href, ev.after_page.href
            ),
        );
    }

    if ev.target_removed || !ev.after_el.found {
        return (
            Effect::Changed,
            "target element removed from DOM after click".to_string(),
        );
    }

    if ev.sync_mutations.count > 0 {
        return (
            Effect::Changed,
            format!(
                "DOM updated on click ({} synchronous mutation(s), page text len {} -> {})",
                ev.sync_mutations.count, ev.before_page.text_len, ev.after_page.text_len
            ),
        );
    }

    let structure_moved = ev.async_mutations.el_added > 0
        || ev.async_mutations.el_removed > 0
        || ev.before_page.el_count != ev.after_page.el_count
        || ev.before_page.dialogs != ev.after_page.dialogs;
    if structure_moved {
        return (
            Effect::Changed,
            format!(
                "page DOM structure changed after click (elements +{}/-{}, dialogs {} -> {})",
                ev.async_mutations.el_added,
                ev.async_mutations.el_removed,
                ev.before_page.dialogs,
                ev.after_page.dialogs
            ),
        );
    }

    if ev.before_page.title != ev.after_page.title {
        return (
            Effect::Changed,
            format!(
                "page title changed (\"{}\" -> \"{}\")",
                truncate(&ev.before_page.title, 40),
                truncate(&ev.after_page.title, 40)
            ),
        );
    }

    if ev.before_page.text_hash != ev.after_page.text_hash || ev.async_mutations.count > 0 {
        return (
            Effect::Unverifiable,
            "click dispatched; only page text or attributes moved during wait while target state stayed unchanged (async feedback or a background timer; call browser_state to confirm before retrying)".to_string(),
        );
    }

    let reading = if ev.before_el.comparable() {
        ev.after_el.fields().join(",")
    } else {
        "no state on this element and no DOM, text, or URL change observed".to_string()
    };
    (Effect::Unchanged, reading)
}

const PAGE_SIGNAL_JS: &str = r#"(() => {
    const body = document.body;
    const text = body ? (body.innerText || '') : '';
    let h = 2166136261 >>> 0;
    for (let i = 0; i < text.length; i++) {
        h ^= text.charCodeAt(i);
        h = Math.imul(h, 16777619) >>> 0;
    }
    let dialogs = 0;
    try {
        const list = document.querySelectorAll('dialog[open], [role="dialog"], [role="alertdialog"]');
        for (const d of list) {
            const r = d.getBoundingClientRect();
            if (r.width > 0 && r.height > 0) dialogs++;
        }
    } catch (_) {}
    let href = '';
    try {
        href = String((window.top && window.top.location) ? window.top.location.href : (location.href || ''));
    } catch (_) {
        href = String(location.href || '');
    }
    return {
        href,
        title: String(document.title || ''),
        el_count: document.getElementsByTagName('*').length,
        dialogs,
        text_hash: h,
        text_len: text.length,
    };
})()"#;

const SUMMARIZE_MUTATIONS_JS: &str = r#"((records) => {
    let count = 0, el_added = 0, el_removed = 0, char_data = 0;
    for (const m of records) {
        count++;
        if (m.type === 'characterData') { char_data++; continue; }
        if (m.type === 'childList') {
            for (const n of m.addedNodes) if (n.nodeType === 1) el_added++;
            for (const n of m.removedNodes) if (n.nodeType === 1) el_removed++;
        }
    }
    return { count, el_added, el_removed, char_data };
})"#;

/// Expand click-observation JS helpers into an expression/function body. `__HAS_EL__`
/// is `true` when a local `const el` binding exists in scope, otherwise `false`.
fn click_helpers_js(has_el: bool) -> String {
    r#"
const __cuaEl = __HAS_EL__ ? el : null;
const __cuaDoc = (__cuaEl && __cuaEl.ownerDocument) ? __cuaEl.ownerDocument : document;
const __cuaWin = __cuaDoc.defaultView || window;
const __cuaInstallObs = () => {
    if (__cuaWin.__cuaClickObs) { try { __cuaWin.__cuaClickObs.disconnect(); } catch (_) {} }
    const root = __cuaDoc.documentElement || __cuaDoc.body || __cuaDoc;
    const obs = new MutationObserver(() => {});
    obs.observe(root, {
        childList: true, subtree: true, characterData: true,
        attributes: true, attributeFilter: ['class', 'hidden', 'open', 'aria-expanded', 'aria-selected', 'disabled', 'value', 'checked']
    });
    __cuaWin.__cuaClickObs = obs;
};
const __cuaCleanupObs = () => {
    if (__cuaWin.__cuaClickObs) {
        try { __cuaWin.__cuaClickObs.disconnect(); } catch (_) {}
        try { delete __cuaWin.__cuaClickObs; } catch (_) { __cuaWin.__cuaClickObs = undefined; }
    }
};
const __cuaTakeStats = () => {
    if (!__cuaWin.__cuaClickObs) return { count: 0, el_added: 0, el_removed: 0, char_data: 0 };
    return (__SUMMARIZE__)(__cuaWin.__cuaClickObs.takeRecords());
};
const __cuaSample = () => ({
    st: __cuaEl ? (__READ_EL__)(__cuaEl) : { found: false },
    page: __PAGE_SIGNAL__,
    stats: __cuaTakeStats(),
    connected: __cuaEl ? (__cuaEl.isConnected !== false) : false,
});
"#
    .replace("__HAS_EL__", if has_el { "true" } else { "false" })
    .replace("__SUMMARIZE__", SUMMARIZE_MUTATIONS_JS)
    .replace("__READ_EL__", READ_ELEMENT_STATE_JS)
    .replace("__PAGE_SIGNAL__", PAGE_SIGNAL_JS)
}

fn expand_page_signal_js() -> String {
    PAGE_SIGNAL_JS.to_string()
}

/// How to re-read the clicked element during the async observation window.
const LOCAL_SYNC_OBS_JS: &str = r#"
const __cuaDoc = (el && el.ownerDocument) ? el.ownerDocument : document;
const __cuaObs = new MutationObserver(() => {});
__cuaObs.observe(__cuaDoc.documentElement || __cuaDoc, {
    childList: true, subtree: true, characterData: true,
    attributes: true, attributeFilter: ['class', 'hidden', 'open', 'aria-expanded', 'aria-selected', 'disabled', 'value', 'checked']
});
"#;

struct ClickVerdictInput<'a> {
    probe: ClickProbe<'a>,
    target_label: String,
    before_el: ElementState,
    before_page: PageSignal,
    after_sync_el: ElementState,
    after_sync_page: PageSignal,
    sync_mutations: DomMutationStats,
    target_removed_sync: bool,
    shot_before: Vec<u8>,
}

enum ClickProbe<'a> {
    Selector(&'a str),
    RefObject {
        object_id: &'a str,
        session_id: Option<&'a str>,
    },
}

pub fn judge_element_states(
    before: Option<&ElementState>,
    after: Option<&ElementState>,
) -> Option<cua_core::Effect> {
    use cua_core::Effect;
    let before = before.filter(|s| s.comparable())?;
    let after = after.filter(|s| s.comparable())?;
    // `text` is deliberately not compared: it is the page's own wording and any
    // re-render moves it, which would report `changed` for a click that did nothing.
    let moved = before.checked != after.checked
        || before.selected != after.selected
        || before.expanded != after.expanded
        || before.disabled != after.disabled
        || before.value != after.value;
    Some(if moved {
        Effect::Changed
    } else {
        Effect::Unchanged
    })
}

/// Compare two screenshots taken with the same encoder settings.
///
/// Coarse on purpose. The JPEG encoder here is deterministic for identical input, so
/// identical bytes are a real signal that nothing in the viewport moved; different
/// bytes only say "something in the picture changed", which an animation can also do.
/// That is good enough as the fallback when an element publishes no state, and it is
/// not presented as more than it is.
pub fn judge_pixels(before: &[u8], after: &[u8]) -> Option<cua_core::Effect> {
    use cua_core::Effect;
    if before.is_empty() || after.is_empty() {
        return None;
    }
    Some(if before == after {
        Effect::Unchanged
    } else {
        Effect::Changed
    })
}

/// Did the field end up holding exactly the text that was asked for?
///
/// A plain input is an equality test, because that is what "typed into it" means.
pub fn judge_text_assignment(expected: &str, read_back: Option<&str>) -> cua_core::Effect {
    use cua_core::Effect;
    match read_back {
        Some(actual) if actual == expected => Effect::Changed,
        Some(_) => Effect::Unchanged,
        None => Effect::Unverifiable,
    }
}

/// The three standards for a rich-text insertion, checked instead of equality.
///
/// A contenteditable holds markup and the editor rewrites what it is given, so
/// "equal to what we sent" is not the right test -- but "nothing appeared" must not
/// pass either. The three are: the region is not empty, the length it gained accounts
/// for what was inserted, and the distinctive phrase we sent is actually in there.
/// `key_phrase` is a substring chosen by the caller, never the whole payload.
pub fn judge_inserted_text(
    before_len: usize,
    after_len: usize,
    inserted: &str,
    key_phrase: &str,
    after_text: &str,
) -> cua_core::Effect {
    use cua_core::Effect;
    let gained = after_len.saturating_sub(before_len);
    let wanted = inserted.chars().count();
    let non_empty = !after_text.trim().is_empty();
    let length_accounts = wanted == 0 || gained >= wanted;
    let phrase_present = !key_phrase.trim().is_empty() && after_text.contains(key_phrase);
    if non_empty && length_accounts && phrase_present {
        Effect::Changed
    } else {
        Effect::Unchanged
    }
}

/// The distinctive fragment of an insertion: the middle of it, so a placeholder or a
/// leading/trailing space does not look like a successful write.
pub fn key_phrase_of(text: &str) -> String {
    let trimmed = text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return trimmed.to_string();
    }
    let start = chars.len() / 4;
    chars
        .iter()
        .skip(start)
        .take(chars.len() / 2)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The three standards applied to the two readings of a rich-text region.
fn insertion_ok(before: &ElementState, after: &ElementState, inserted: &str) -> bool {
    let before_text = before.text.clone().unwrap_or_default();
    let after_text = after.text.clone().unwrap_or_default();
    judge_inserted_text(
        before_text.chars().count(),
        after_text.chars().count(),
        inserted,
        &key_phrase_of(inserted),
        &after_text,
    ) == cua_core::Effect::Changed
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

/// Result for one field in [`BrowserSession::fill_form`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormFieldResult {
    pub target: String,
    pub ok: bool,
    pub note: String,
}

/// Request parameters for [`BrowserSession::extract_structured`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractRequest {
    pub mode: String,
    pub selectors: Option<std::collections::BTreeMap<String, String>>,
    pub limit: usize,
}

/// Whether `url` is Chrome's built-in network error page (`chrome-error://...`).
/// Only that internal scheme is matched — never lookalike `https://chrome-error...` hosts.
pub fn is_chrome_error_url(url: &str) -> bool {
    url.trim()
        .to_ascii_lowercase()
        .starts_with("chrome-error://")
}

/// Build the single-evaluation extraction JavaScript for `tables`, `fields`, `links`, or `text`.
pub fn build_extract_js(req: &ExtractRequest) -> Result<String> {
    let limit = req.limit.clamp(1, 200);
    match req.mode.trim().to_ascii_lowercase().as_str() {
        "tables" => Ok(format!(
            r#"(() => {{
                const tables = Array.from(document.querySelectorAll('table')).slice(0, {limit});
                return tables.map((tbl, idx) => {{
                    const rows = Array.from(tbl.querySelectorAll('tr')).slice(0, {limit});
                    return {{
                        table_index: idx,
                        rows: rows.map(tr => Array.from(tr.querySelectorAll('th, td')).map(c => (c.innerText || '').trim()))
                    }};
                }});
            }})()"#
        )),
        "fields" => {
            let map = req
                .selectors
                .as_ref()
                .ok_or_else(|| anyhow!("`extract` mode `fields` requires a `selectors` object"))?;
            let entries: Vec<(String, String)> = map
                .iter()
                .take(50)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let entries_json = serde_json::to_string(&entries)?;
            Ok(format!(
                r#"(() => {{
                    const pairs = {entries_json};
                    const out = {{}};
                    for (const [key, raw] of pairs) {{
                        const el = {FIND};
                        out[key] = el ? ((el.value !== undefined && el.tagName !== 'LI') ? String(el.value) : (el.innerText || el.textContent || '').trim()) : null;
                    }}
                    return out;
                }})()"#,
                entries_json = entries_json,
                FIND = FIND_ELEMENT_JS,
            ))
        }
        "links" => Ok(format!(
            r#"(() => {{
                return Array.from(document.querySelectorAll('a[href]'))
                    .slice(0, {limit})
                    .map(a => ({{ text: (a.innerText || '').trim().slice(0, 120), href: a.href }}));
            }})()"#
        )),
        "text" => Ok(format!(
            r#"(() => ({{
                url: location.href,
                title: document.title,
                text: (document.body ? document.body.innerText : '').slice(0, {max_chars})
            }}))()"#,
            max_chars = (limit * 200).clamp(1000, 20_000)
        )),
        other => bail!("unsupported extract mode `{other}`: expected tables|fields|links|text"),
    }
}

/// Return the canonical accessibility ref (`f0-42`) if `selector` addresses an
/// `ax_candidates` ref directly (either `"f0-42"` or `"ref:f0-42"`).
pub fn strip_ax_ref(selector: &str) -> Option<&str> {
    let trimmed = selector.trim();
    let candidate = trimmed.strip_prefix("ref:").unwrap_or(trimmed).trim();
    let (prefix, id_part) = candidate.split_once('-')?;
    let frame_num = prefix.strip_prefix('f')?;
    if frame_num.is_empty()
        || !frame_num.bytes().all(|b| b.is_ascii_digit())
        || id_part.is_empty()
        || !id_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(candidate)
}

/// True when `selector` uses the direct `<frame>-<backendNodeId>` ref syntax.
pub fn is_ax_ref(selector: &str) -> bool {
    strip_ax_ref(selector).is_some()
}

/// Persist a resolved selector into `StateDb::element_cache` only when it resolved
/// uniquely (`match_count == 1`), outside `<canvas>` and cross-origin `<iframe>`s.
fn maybe_cache_selector_in_db(
    db: &cua_core::state::StateDb,
    scope_url: &str,
    selector: &str,
    canonical_hint: &str,
    tag: &str,
    cross_origin_iframe: bool,
    match_count: usize,
) -> bool {
    if !cua_core::state::is_cacheable_selector_hit(tag, cross_origin_iframe, match_count) {
        return false;
    }
    db.element_cache_upsert(scope_url, selector, canonical_hint)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_error_url_matches_only_internal_error_scheme() {
        assert!(is_chrome_error_url("chrome-error://chromewebdata/"));
        assert!(is_chrome_error_url("  CHROME-ERROR://chromewebdata/  "));
        assert!(!is_chrome_error_url("https://chrome-error.example.com/"));
        assert!(!is_chrome_error_url(
            "https://example.com/?u=chrome-error://"
        ));
        assert!(!is_chrome_error_url("chrome://settings"));
        assert!(!is_chrome_error_url("about:blank"));
    }

    #[test]
    fn extract_js_accepts_only_concrete_modes_not_batch_selector() {
        let base = |mode: &str| ExtractRequest {
            mode: mode.to_string(),
            selectors: None,
            limit: 5,
        };
        for mode in ["tables", "links", "text"] {
            assert!(build_extract_js(&base(mode)).is_ok(), "mode {mode}");
        }
        let batch_err = build_extract_js(&base("batch")).unwrap_err().to_string();
        assert!(batch_err.contains("unsupported extract mode `batch`"));
    }

    /// A 1440x900 viewport in a window with a 8px side border and a 78px browser
    /// bar, on a 1920x1080 screen, at 125% OS scaling.
    fn window_at_origin() -> WindowGeometry {
        WindowGeometry {
            screen_x: 0.0,
            screen_y: 0.0,
            outer_w: 1456.0,
            outer_h: 986.0,
            inner_w: 1440.0,
            inner_h: 900.0,
            screen_w: 1920.0,
            screen_h: 1080.0,
            dpr: 1.25,
        }
    }

    #[test]
    fn the_viewport_centre_maps_past_the_window_frame() {
        let geo = window_at_origin();
        // 720,450 in the page is 8px of border and 78px of chrome further out.
        assert_eq!(
            viewport_to_screen(&geo, 720.0, 450.0, 1.0),
            Some(cua_core::Point::new(728, 528))
        );
        // The same element in a window dragged to (400,120) moves with it.
        let moved = WindowGeometry {
            screen_x: 400.0,
            screen_y: 120.0,
            ..geo
        };
        assert_eq!(
            viewport_to_screen(&moved, 720.0, 450.0, 1.0),
            Some(cua_core::Point::new(1128, 648))
        );
    }

    #[test]
    fn a_zoomed_page_maps_back_to_the_element_it_was_measured_on() {
        let geo = window_at_origin();
        // Page zoom 1.25: the element centre reads 1.25x further out, so dividing
        // by the zoom must land on the same screen pixel as the unzoomed reading.
        let zoomed = viewport_to_screen(&geo, 720.0 * 1.25, 450.0 * 1.25, 1.25);
        assert_eq!(zoomed, viewport_to_screen(&geo, 720.0, 450.0, 1.0));
    }

    #[test]
    fn a_point_on_no_screen_is_refused_rather_than_guessed() {
        let geo = window_at_origin();
        assert_eq!(viewport_to_screen(&geo, 5000.0, 450.0, 1.0), None);
        assert_eq!(viewport_to_screen(&geo, 720.0, 5000.0, 1.0), None);
        // A window that reports no frame at all is not a mapping failure to hide.
        assert_eq!(
            viewport_to_screen(
                &WindowGeometry {
                    inner_w: 0.0,
                    ..geo
                },
                10.0,
                10.0,
                1.0
            ),
            None
        );
    }

    #[test]
    fn headless_and_unmeasured_targets_skip_without_touching_the_mover() {
        let geo = window_at_origin();
        assert_eq!(
            plan_pointer(false, Some(10.0), Some(10.0), Some(&geo), 1.0),
            Err(PointerSkip::Headless)
        );
        assert_eq!(
            plan_pointer(true, Some(10.0), None, Some(&geo), 1.0),
            Err(PointerSkip::NoCentre)
        );
        assert_eq!(
            plan_pointer(true, Some(10.0), Some(10.0), None, 1.0),
            Err(PointerSkip::Unmappable)
        );
        assert!(plan_pointer(true, Some(10.0), Some(10.0), Some(&geo), 1.0).is_ok());
    }

    #[tokio::test]
    async fn a_mover_that_cannot_move_never_reaches_the_action() {
        let broken: PointerMover = Arc::new(|_| Err(anyhow!("no display, no permission")));
        assert!(
            !park_cursor(&broken, cua_core::Point::new(10, 10)).await,
            "the failure is reported as 'did not indicate', not propagated"
        );
    }

    #[tokio::test]
    async fn the_cursor_is_parked_on_the_mapped_point_and_nothing_else() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let mover: PointerMover = Arc::new(move |p| {
            sink.lock().unwrap().push(p);
            Ok(())
        });
        assert!(park_cursor(&mover, cua_core::Point::new(728, 528)).await);
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[cua_core::Point::new(728, 528)],
            "one move, no button press in sight"
        );
    }

    /// Profile directories live in a shared temp dir and are found by prefix, so
    /// these tests take turns. An async lock, because the guard is held across
    /// awaits.
    fn temp_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    async fn temp_slot() -> tokio::sync::MutexGuard<'static, ()> {
        temp_lock().lock().await
    }

    fn leftover_profiles() -> Vec<PathBuf> {
        let prefix = format!("cua-hub-browser-{}-", std::process::id());
        std::fs::read_dir(std::env::temp_dir())
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with(&prefix))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A browser that exits at once, so `wait_for_debugger` is the failing step.
    fn unresponsive_browser() -> PathBuf {
        #[cfg(windows)]
        {
            PathBuf::from("cmd")
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/bin/true")
        }
    }

    #[tokio::test]
    async fn a_profile_directory_is_never_reused() {
        let _slot = temp_slot().await;
        let first = fresh_profile_dir().unwrap();
        let second = fresh_profile_dir().unwrap();
        assert_ne!(first, second, "two launches cannot share a profile");
        // Both were created, not merely named: `create_dir` only succeeds on a
        // name that had no contents, so a leaked profile can never be adopted.
        assert!(first.is_dir() && second.is_dir());
        std::fs::remove_dir_all(&first).unwrap();
        std::fs::remove_dir_all(&second).unwrap();
    }

    #[tokio::test]
    async fn a_stale_profile_is_never_adopted() {
        let _slot = temp_slot().await;
        let dir = fresh_profile_dir().unwrap();
        // What a crashed launch leaves behind is exactly this: a directory with
        // someone else's state in it.
        std::fs::write(dir.join("Cookies"), b"a previous run's state").unwrap();
        assert!(
            !claim_profile_dir(&dir).unwrap(),
            "an occupied profile directory was handed out again"
        );
        let next = fresh_profile_dir().unwrap();
        assert_ne!(next, dir, "the mint landed on the stale directory");
        assert!(
            !next.join("Cookies").exists(),
            "the new profile inherited the stale one's files"
        );
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&next).unwrap();
    }

    #[tokio::test]
    async fn a_bare_browser_name_is_found_through_path() {
        let _slot = temp_slot().await;
        // A unique scratch directory standing in for one PATH entry. The process
        // environment is never mutated, so the test stays parallel-safe.
        let dir = fresh_profile_dir().unwrap();
        let name = format!("cua-hub-fake-browser{}", std::env::consts::EXE_SUFFIX);
        let planted = dir.join(&name);
        std::fs::write(&planted, b"not a real browser").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let found = resolve_candidate(Path::new(&name), dir.as_os_str())
            .expect("a bare name listed in PATH must resolve to the planted file");
        assert_eq!(found, planted, "the answer must be an absolute path");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Same name, same file, no execute bit. `Path::exists` accepted it;
            // a text file on PATH is not something we can spawn.
            std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                resolve_candidate(Path::new(&name), dir.as_os_str()),
                None,
                "a non-executable file is not a browser"
            );
        }

        // A directory that merely has the right name is not launchable either.
        let lookalike = dir.join(format!("cua-hub-lookalike{}", std::env::consts::EXE_SUFFIX));
        std::fs::create_dir(&lookalike).unwrap();
        assert_eq!(
            resolve_candidate(Path::new(lookalike.file_name().unwrap()), dir.as_os_str()),
            None,
            "a directory is not an executable"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_dropped_guard_kills_a_live_child_and_removes_the_profile() {
        let _slot = temp_slot().await;
        let child = slow_child();
        let pid = child.id();
        let dir = fresh_profile_dir().unwrap();
        assert!(process_is_alive(pid), "the fixture child is running");
        let mut guard = PendingBrowser::owns_dir(dir.clone());
        guard.attach(child);
        drop(guard);
        assert!(
            !process_is_alive(pid),
            "pid {pid} outlived the guard that owned it"
        );
        assert!(
            !dir.exists(),
            "the profile outlived the guard that owned it"
        );
    }

    #[tokio::test]
    async fn a_committed_guard_leaves_both_the_child_and_the_profile_alone() {
        let _slot = temp_slot().await;
        let child = slow_child();
        let pid = child.id();
        let dir = fresh_profile_dir().unwrap();
        let mut guard = PendingBrowser::owns_dir(dir.clone());
        guard.attach(child);
        let (mut child, handed_dir) = guard.commit();
        drop(guard);
        assert!(process_is_alive(pid), "committing must not kill");
        assert!(
            handed_dir == dir && dir.is_dir(),
            "committing must not delete"
        );
        let _ = child.kill();
        let _ = child.wait();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `BrowserSession` is not `Debug`, so `expect_err` is unavailable; fail the
    /// test with the session dropped instead (its own `Drop` cleans up).
    async fn launch_failure(binary: &Path, attempts: u32) -> anyhow::Error {
        match launch_with(binary, LaunchOptions::default(), attempts).await {
            Err(e) => e,
            Ok(_session) => panic!("expected a launch that never reaches devtools"),
        }
    }

    #[tokio::test]
    async fn a_failed_launch_leaves_no_profile_behind() {
        let _slot = temp_slot().await;
        let before = leftover_profiles();
        let err = launch_failure(&unresponsive_browser(), 2).await;
        assert!(
            err.to_string().contains("debugger never came up"),
            "unexpected error: {err}"
        );
        assert_eq!(
            leftover_profiles(),
            before,
            "the failed launch leaked its profile directory"
        );
    }

    #[tokio::test]
    async fn a_launch_that_cannot_spawn_leaves_no_profile_behind() {
        let _slot = temp_slot().await;
        let before = leftover_profiles();
        let err = launch_failure(Path::new("cua-hub-no-such-browser-9f3a2"), 1).await;
        assert!(
            err.to_string().contains("failed to launch"),
            "unexpected error: {err}"
        );
        assert_eq!(
            leftover_profiles(),
            before,
            "a launch that never spawned still created and abandoned a profile"
        );
    }

    #[tokio::test]
    async fn a_failed_launch_names_the_pid_it_killed() {
        let _slot = temp_slot().await;
        let text = format!("{:#}", launch_failure(&unresponsive_browser(), 1).await);
        // The chain must carry the child pid: without it an operator cannot tell
        // a bad `CUA_HUB_BROWSER` path from a browser that started and hung.
        let pid_part = text
            .split("debugger never came up for pid ")
            .nth(1)
            .unwrap_or_default();
        assert!(
            pid_part.chars().next().is_some_and(|c| c.is_ascii_digit()),
            "error does not report the killed pid: {text}"
        );
    }

    #[tokio::test]
    async fn failed_steel_attach_releases_the_created_session() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        for (payload, expected, expected_releases) in [
            (json!({"id": "s1"}), "missing websocketUrl", 1),
            (
                json!({"id": "s1", "websocketUrl": format!("ws://{addr}/cdp")}),
                "failed to connect",
                1,
            ),
            (json!({"id": " "}), "missing websocketUrl", 0),
        ] {
            let mut releases = 0;
            let server = async {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(stream);
                    let mut headers = String::new();
                    while !headers.ends_with("\r\n\r\n") {
                        assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
                    }
                    for (name, value) in headers.lines().filter_map(|line| line.split_once(':')) {
                        if name.eq_ignore_ascii_case("content-length") {
                            let len = value.trim().parse::<usize>().unwrap();
                            stream.read_exact(&mut vec![0; len]).await.unwrap();
                        }
                    }
                    let (status, body) = match headers.lines().next().unwrap() {
                        "POST /v1/sessions HTTP/1.1" => (200, payload.to_string()),
                        "GET /cdp HTTP/1.1" => (503, String::new()),
                        "POST /v1/sessions/s1/release HTTP/1.1" => {
                            releases += 1;
                            (500, String::new()) // cleanup must not replace the attach error
                        }
                        request => panic!("unexpected request: {request}"),
                    };
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            };
            let opts = LaunchOptions {
                transport: Some(BrowserTransport::SteelApi {
                    api_url: format!("http://{addr}"),
                    api_key: None,
                }),
                ..Default::default()
            };
            let err = tokio::select! {
                result = launch(opts) => result.err().expect("attach must fail"),
                _ = server => unreachable!(),
                _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("launch timed out"),
            };
            assert!(err.to_string().contains(expected), "{err}");
            assert_eq!(releases, expected_releases, "payload: {payload}");
        }
    }

    /// The check CI cannot make without a browser, and the one that caught the
    /// real bug: the process we spawn is not always the browser process, so a
    /// session drop must leave no profile directory, no answering devtools port,
    /// and no browser still running with our profile.
    #[tokio::test]
    #[ignore = "needs a local Chrome/Edge; run: cargo test -p cua-engine-browser -- --ignored"]
    async fn a_real_browser_session_leaves_nothing_behind() {
        let _slot = temp_slot().await;
        let binary = find_browser().expect("set CUA_HUB_BROWSER to a Chrome/Edge executable");
        let before = leftover_profiles();
        let session = launch_with(&binary, LaunchOptions::default(), 80)
            .await
            .expect("launch a real browser");
        let dir = session
            .profile_dir
            .clone()
            .expect("owned launch must have a profile directory");
        let port = session.port;
        assert!(
            dir.is_dir(),
            "the profile should exist while the session runs"
        );
        drop(session);

        assert!(!dir.exists(), "profile {dir:?} survived the session drop");
        let still_serving = reqwest::get(format!("http://127.0.0.1:{port}/json/version"))
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        assert!(
            !still_serving,
            "devtools port {port} still answers: a browser process survived the drop"
        );
        assert_eq!(
            pids_using_profile(&dir),
            Vec::<u32>::new(),
            "browser processes still reference the deleted profile"
        );
        assert_eq!(
            leftover_profiles(),
            before,
            "teardown left a profile directory in the temp dir"
        );
    }
    fn state(checked: Option<bool>, value: Option<&str>) -> ElementState {
        ElementState {
            found: true,
            kind: "checkbox".into(),
            checked,
            selected: None,
            expanded: None,
            disabled: Some(false),
            value: value.map(str::to_string),
            text: Some("x".into()),
        }
    }

    #[test]
    fn a_state_move_on_the_element_is_the_verdict_for_a_click() {
        use cua_core::Effect;
        assert_eq!(
            judge_element_states(
                Some(&state(Some(false), None)),
                Some(&state(Some(true), None))
            ),
            Some(Effect::Changed)
        );
        assert_eq!(
            judge_element_states(
                Some(&state(Some(true), None)),
                Some(&state(Some(true), None))
            ),
            Some(Effect::Unchanged)
        );
        // The page's own wording is not evidence: `text` is left out on purpose, or
        // every repaint would look like a click that did something.
        let mut original = state(Some(true), None);
        original.text = Some("x".into());
        let mut reworded = state(Some(true), None);
        reworded.text = Some("completely different wording".into());
        assert_eq!(
            judge_element_states(Some(&original), Some(&reworded)),
            Some(Effect::Unchanged)
        );
    }

    #[test]
    fn an_element_that_says_nothing_gets_no_verdict_rather_than_a_free_ok() {
        // `comparable()` false on both sides sends the caller to pixels, and failing
        // that to `unverifiable` -- never the bare "OK" this used to return.
        let mute = ElementState {
            found: true,
            kind: "other".into(),
            ..Default::default()
        };
        assert!(!mute.comparable());
        assert_eq!(judge_element_states(Some(&mute), Some(&mute)), None);
        assert_eq!(judge_element_states(None, Some(&mute)), None);
    }

    #[test]
    fn identical_pixels_are_a_real_signal_and_a_failed_capture_is_none() {
        use cua_core::Effect;
        assert_eq!(judge_pixels(b"abc", b"abc"), Some(Effect::Unchanged));
        assert_eq!(judge_pixels(b"abc", b"abd"), Some(Effect::Changed));
        assert_eq!(judge_pixels(b"", b"abc"), None);
    }

    #[test]
    fn a_field_holding_other_text_did_not_take_the_text() {
        use cua_core::Effect;
        assert_eq!(judge_text_assignment("abc", Some("abc")), Effect::Changed);
        assert_eq!(judge_text_assignment("abc", Some("ab")), Effect::Unchanged);
        assert_eq!(judge_text_assignment("abc", None), Effect::Unverifiable);
    }

    #[test]
    fn rich_text_is_judged_by_three_standards_not_by_equality() {
        use cua_core::Effect;
        let inserted = "追加的文字 APPENDED-OK";
        let phrase = key_phrase_of(inserted);
        assert!(
            phrase.chars().count() >= 4,
            "a slice of the payload, not the whole thing: {phrase}"
        );
        assert_eq!(
            judge_inserted_text(
                8,
                8 + inserted.chars().count(),
                inserted,
                &phrase,
                "已有内容 追加的文字 APPENDED-OK",
            ),
            Effect::Changed,
            "existing content kept plus the phrase present is what append means"
        );
        assert_eq!(
            judge_inserted_text(8, 8, inserted, &phrase, ""),
            Effect::Unchanged,
            "nothing appeared"
        );
        assert_eq!(
            judge_inserted_text(
                8,
                8 + inserted.chars().count(),
                inserted,
                &phrase,
                "已有内容 别的字",
            ),
            Effect::Unchanged,
            "length alone is not proof: the phrase has to be in there"
        );
        assert_eq!(
            judge_inserted_text(30, 12, inserted, &phrase, "truncated"),
            Effect::Unchanged,
            "the content went DOWN -- an overwrite that destroyed text is not a successful insert"
        );
    }

    #[test]
    fn a_short_payload_is_its_own_key_phrase() {
        assert_eq!(key_phrase_of("  ok  "), "ok");
        assert_eq!(key_phrase_of("12345678"), "12345678");
    }

    /// The three items of the urgent contract, against a real page.
    ///
    /// Ignored by default because it launches a browser. Run with
    /// `cargo test -p cua-engine-browser -- --ignored readback_verdicts`.
    #[test]
    fn click_effect_decision_distinguishes_real_change_from_background_noise() {
        use cua_core::Effect;

        let btn = || ElementState {
            found: true,
            kind: "button".to_string(),
            disabled: Some(false),
            ..Default::default()
        };
        let page = |href: &str, text_hash: u32| PageSignal {
            href: href.to_string(),
            title: "t".to_string(),
            el_count: 10,
            dialogs: 0,
            text_hash,
            text_len: 20,
        };
        let judge = |before: &ElementState,
                     after: &ElementState,
                     removed: bool,
                     after_page: PageSignal,
                     sync: DomMutationStats,
                     async_m: DomMutationStats| {
            let bp = page("http://example.test/", 1);
            decide_click_effect(&ClickEvidence {
                before_el: before,
                after_el: after,
                target_removed: removed,
                before_page: &bp,
                after_page: &after_page,
                sync_mutations: sync,
                async_mutations: async_m,
            })
        };
        let before = btn();
        let zero = DomMutationStats::default();

        // 1. Element's own semantic state changed -> changed with field diff.
        let mut cb_before = before.clone();
        cb_before.kind = "checkbox".to_string();
        cb_before.checked = Some(false);
        let mut cb_after = cb_before.clone();
        cb_after.checked = Some(true);
        let (eff, why) = judge(
            &cb_before,
            &cb_after,
            false,
            page("http://example.test/", 1),
            zero,
            zero,
        );
        assert_eq!(eff, Effect::Changed);
        assert_eq!(why, "checked Some(false)->Some(true)");

        // 2. THE BUG REGRESSION: button's own attributes stay identical (disabled=false),
        // but its inner <span> text changed synchronously during click.
        let after_same_btn = btn();
        let (eff, why) = judge(
            &before,
            &after_same_btn,
            false,
            page("http://example.test/", 2),
            DomMutationStats {
                count: 1,
                el_added: 0,
                el_removed: 0,
                char_data: 0,
            },
            zero,
        );
        assert_eq!(eff, Effect::Changed, "inner text sync mutation: {why}");

        // 3. SPA history.pushState changes URL while button stays mounted & unchanged.
        let (eff, why) = judge(
            &before,
            &after_same_btn,
            false,
            page("http://example.test/next", 1),
            zero,
            zero,
        );
        assert_eq!(eff, Effect::Changed);
        assert!(why.contains("url navigated"), "{why}");

        // 4. Async DOM element insertion (toast / dropdown / list item) -> changed.
        let (eff, _) = judge(
            &before,
            &after_same_btn,
            false,
            page("http://example.test/", 3),
            zero,
            DomMutationStats {
                count: 1,
                el_added: 1,
                el_removed: 0,
                char_data: 0,
            },
        );
        assert_eq!(eff, Effect::Changed);

        // 5. Target removed from DOM by the click (e.g. delete row button) -> changed.
        let gone = ElementState {
            found: false,
            ..Default::default()
        };
        let (eff, why) = judge(
            &before,
            &gone,
            true,
            page("http://example.test/", 1),
            zero,
            zero,
        );
        assert_eq!(eff, Effect::Changed);
        assert!(why.contains("removed"), "{why}");

        // 6. Background clock tick ONLY changes characterData / text_hash asynchronously:
        // must NOT claim `changed` (chain would advance blindly) and must NOT claim
        // `unchanged` (flow would count a failed repeat and abort chains).
        let (eff, why) = judge(
            &before,
            &after_same_btn,
            false,
            page("http://example.test/", 999),
            zero,
            DomMutationStats {
                count: 4,
                el_added: 0,
                el_removed: 0,
                char_data: 4,
            },
        );
        assert_eq!(eff, Effect::Unverifiable, "{why}");
        assert!(why.contains("browser_state"), "{why}");

        // 7. Truly dead button: nothing changed anywhere -> unchanged.
        let (eff, _) = judge(
            &before,
            &after_same_btn,
            false,
            page("http://example.test/", 1),
            zero,
            zero,
        );
        assert_eq!(eff, Effect::Unchanged);
    }

    #[tokio::test]
    #[ignore = "launches a real browser"]
    async fn click_effect_tracks_feedback_beyond_button_attributes() {
        let _slot = temp_slot().await;
        let binary = find_browser().expect("set CUA_HUB_BROWSER to a Chrome/Edge executable");
        let html = r#"<!doctype html><meta charset=utf-8><title>cua click effect fixture</title>
          <button id="b"><span id="txt">INIT</span></button>
          <button id="add">add item</button><ul id="list"></ul>
          <button id="noop">noop</button>
          <div id="clock">0</div>
          <button id="push">go</button>
          <div id="row"><button id="del">delete</button></div>
          <script>
            document.getElementById('b').addEventListener('click', () => {
              document.getElementById('txt').textContent = 'CLICKED';
            });
            document.getElementById('add').addEventListener('click', () => {
              setTimeout(() => {
                const li = document.createElement('li');
                li.textContent = 'row';
                document.getElementById('list').appendChild(li);
              }, 80);
            });
            document.getElementById('push').addEventListener('click', () => {
              history.pushState({}, '', '#after-push');
            });
            document.getElementById('del').addEventListener('click', () => {
              document.getElementById('row').remove();
            });
          </script>"#;
        let file = std::env::temp_dir().join("cua-click-effect-fixture.html");
        std::fs::write(&file, html).unwrap();
        let url = format!("file:///{}", file.display().to_string().replace('\\', "/"));

        let mut session = launch_with(
            &binary,
            LaunchOptions {
                allow_unsafe_schemes: true,
                ..Default::default()
            },
            81,
        )
        .await
        .expect("launch a real browser");
        session.navigate(&url).await.unwrap();

        // A. Button element attributes never change; only inner <span> text does.
        let r = session.click("#b").await.unwrap();
        assert!(r.contains("[effect=changed]"), "inner-text click: {r}");
        let txt = session.read_state("#txt").await.unwrap();
        assert_eq!(txt.text.as_deref(), Some("CLICKED"));

        // B. Async list insertion (React-like setTimeout render) -> changed via element nodes.
        let r = session.click("#add").await.unwrap();
        assert!(r.contains("[effect=changed]"), "async insert click: {r}");

        // C. Target removes its own row -> changed (target removed), not dispatched/unchanged.
        let r = session.click("#del").await.unwrap();
        assert!(r.contains("[effect=changed]"), "self-removing click: {r}");
        assert!(r.contains("removed"), "{r}");

        // D. SPA pushState -> changed via URL.
        let r = session.click("#push").await.unwrap();
        assert!(r.contains("[effect=changed]"), "pushState click: {r}");
        assert!(r.contains("url"), "{r}");

        // E. Background timer changes text asynchronously, clicked button does nothing:
        // must NOT be reported as `changed` (would let a chain advance blindly) nor
        // `unchanged` (would abort chains with stop_on_unchanged and trip flow fallback).
        session
            .eval("setInterval(() => { document.getElementById('clock').textContent = String(Date.now()); }, 40)")
            .await
            .unwrap();
        let r = session.click("#noop").await.unwrap();
        assert!(
            !r.contains("[effect=changed]"),
            "clock noise must not fake change: {r}"
        );
        assert!(
            !r.contains("[effect=unchanged]"),
            "clock noise must not read unchanged: {r}"
        );
        assert!(r.contains("[effect=unverifiable]"), "{r}");

        // F. Same inner-text scenario via accessibility ref (`click_ref`) on a fresh button.
        session
            .eval("document.getElementById('txt').textContent = 'INIT';")
            .await
            .unwrap();
        let doc = session.send("DOM.getDocument", json!({})).await.unwrap();
        let root_id = doc["root"]["nodeId"].as_u64().unwrap();
        let q = session
            .send(
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": "#b" }),
            )
            .await
            .unwrap();
        let node_id = q["nodeId"].as_u64().unwrap();
        let desc = session
            .send("DOM.describeNode", json!({ "nodeId": node_id }))
            .await
            .unwrap();
        let backend_id = desc["node"]["backendNodeId"].as_i64().unwrap();
        let ref_id = format!("f0-{backend_id}");
        let rr = session.click_ref(&ref_id).await.unwrap();
        assert!(rr.contains("clicked ref "), "{rr}");
        assert!(
            rr.contains("[effect=changed]"),
            "ref inner-text click: {rr}"
        );

        let _ = session.close().await;
    }

    #[tokio::test]
    #[ignore = "launches a real browser"]
    async fn readback_verdicts_on_a_real_page() {
        let _slot = temp_slot().await;
        let binary = find_browser().expect("set CUA_HUB_BROWSER to a Chrome/Edge executable");
        let html = "<!doctype html><meta charset=utf-8><title>cua readback fixture</title>\n\
             <input id=agree type=checkbox>\n\
             <input id=field>\n\
             <input id=upper>\n\
             <div id=note contenteditable=true>已有内容 KEEP-ME</div>\n\
             <div id=stub contenteditable=true>seed</div>\n\
             <div id=plainbtn role=button>press me</div>\n\
             <script>\n\
               const up = document.getElementById('upper');\n\
               up.addEventListener('input', () => { up.value = up.value.toUpperCase(); });\n\
               const stub = document.getElementById('stub');\n\
               stub.addEventListener('input', () => { stub.textContent = ''; });\n\
             </script>";
        let file = std::env::temp_dir().join("cua-readback-fixture.html");
        std::fs::write(&file, html).unwrap();
        let url = format!("file:///{}", file.display().to_string().replace('\\', "/"));

        let mut session = launch_with(
            &binary,
            LaunchOptions {
                allow_unsafe_schemes: true,
                ..Default::default()
            },
            80,
        )
        .await
        .expect("launch a real browser");
        // The same order `run_task` uses: the command-line URL is not a guarantee the
        // attached tab is on that page, so navigate and check the page says so.
        session.navigate(&url).await.unwrap();
        let page = session.page_summary().await.unwrap();
        assert!(
            page.title.contains("cua readback fixture"),
            "the fixture did not load: {}",
            page.url
        );

        // 1. click a checkbox: the element's own state is the verdict.
        let first = session.click("#agree").await.unwrap();
        assert!(first.contains("[effect=changed]"), "{first}");
        assert!(
            first.contains("checked Some(false)->Some(true)"),
            "the reading has to be in the note: {first}"
        );
        let second = session.click("#agree").await.unwrap();
        assert!(
            second.contains("checked Some(true)->Some(false)"),
            "the second click has to show it going back: {second}"
        );

        // 2. type into a field: believed only when the field reads back what was sent.
        let typed = session.type_text("#field", "HELLO-世界").await.unwrap();
        assert!(typed.contains("[verified"), "{typed}");

        // negative control: an input that rewrites what it is given must fail, not ok.
        let note = session
            .type_text("#upper", "abc")
            .await
            .expect_err("the fixture uppercases to ABC, which is not what was sent");
        assert!(note.to_string().starts_with("FAILED:"), "{note}");
        assert!(note.to_string().contains("ABC"), "{note}");

        // 3. contenteditable: append at the caret and keep what was already there.
        let rich = session
            .type_text("#note", "追加的文字 APPENDED-OK")
            .await
            .unwrap();
        assert!(rich.contains("[verified"), "{rich}");
        let after = session.read_state("#note").await.unwrap();
        let held = after.text.unwrap_or_default();
        assert!(
            held.contains("KEEP-ME"),
            "the insertion replaced the content instead of appending: {held}"
        );
        assert!(held.contains("APPENDED-OK"), "{held}");

        // negative control: an editor that drops the insertion is reported as a failure.
        let note = session
            .type_text("#stub", "应当留下痕迹的文字 SOME-PHRASE")
            .await
            .expect_err("the fixture clears the contenteditable on input");
        assert!(note.to_string().starts_with("FAILED:"), "{note}");

        // a control that publishes no state never gets a bare ok.
        let mute = session.click("#plainbtn").await.unwrap();
        assert_ne!(mute, "OK", "the answer this work exists to retire");
        assert!(mute.contains("[effect="), "{mute}");
    }

    #[test]
    fn test_scroll_visibility_structures_and_codes() {
        let res = ScrollVisibilityResult {
            ok: false,
            code: "OCCLUDED_BY_FIXED_ELEMENT".into(),
            remedy: "scroll_offset_adjustment_failed_dismiss_header_or_expand".into(),
            occluded_by: Some(OccluderInfo {
                tag: "HEADER".into(),
                id: Some("sticky-nav".into()),
                class_name: Some("site-header fixed-top".into()),
                height: 80.0,
            }),
            visible_ratio: Some(0.1),
            cx: Some(300.0),
            cy: Some(40.0),
        };
        let serialized = serde_json::to_string(&res).unwrap();
        assert!(serialized.contains("OCCLUDED_BY_FIXED_ELEMENT"));
        let deserialized: ScrollVisibilityResult = serde_json::from_str(&serialized).unwrap();
        assert_eq!(res, deserialized);
    }

    /// Stage B 滚动内化 7 大验收用例端到端测试套件 (Spec 第 8 节).
    ///
    /// Run with: `cargo test -p cua-engine-browser -- --ignored stage_b_scroll_internalization_acceptance_suite`.
    #[tokio::test]
    #[ignore = "launches a real browser"]
    async fn stage_b_scroll_internalization_acceptance_suite() {
        let _slot = temp_slot().await;
        let binary = find_browser().expect("set CUA_HUB_BROWSER to a Chrome/Edge executable");
        let html = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>Stage B Acceptance Suite Fixture</title>
<style>
  body { margin: 0; padding: 0; font-family: sans-serif; }
  /* 用例 5: Sticky 吸顶条 (80px 高) */
  header.fixed-top {
    position: fixed; top: 0; left: 0; width: 100%; height: 80px;
    background: rgba(220, 50, 50, 0.95); color: white;
    z-index: 1000; display: flex; align-items: center; padding-left: 20px;
  }
  .spacer-top { height: 90px; }

  /* 用例 3: CSS Scroll-Snap 容器 */
  .snap-container {
    height: 300px; overflow-y: scroll; scroll-snap-type: y mandatory;
    border: 2px solid #333; margin: 20px;
  }
  .snap-section {
    height: 300px; scroll-snap-align: start; padding: 20px; box-sizing: border-box;
  }

  /* 用例 4: 嵌套独立滚动容器 */
  .nested-outer {
    border: 1px solid #666; padding: 10px; margin: 20px; width: 400px;
  }
  .nested-inner {
    height: 120px; overflow-y: scroll; border: 1px dashed #999; padding: 10px;
  }

  /* 用例 6: 自定义非原生单选组件 */
  ul.custom-options { list-style: none; padding: 0; }
  li.option-item {
    display: flex; align-items: center; padding: 8px; margin: 4px 0;
    border: 1px solid #ccc; cursor: pointer;
  }
  li.option-item label.option-badge {
    width: 24px; height: 24px; line-height: 24px; text-align: center;
    background: #eee; border-radius: 50%; margin-right: 10px;
  }
  li.option-item.is-active {
    background: #e6f7ff; border-color: #1890ff; color: #1890ff; font-weight: bold;
  }
  li.option-item.is-active label.option-badge {
    background: #1890ff; color: white;
  }

  /* 用例 2: 超长页面深层控件 (高度 15,000px) */
  .deep-spacer { height: 14500px; background: linear-gradient(white, #f0f0f0); }
</style>
</head>
<body>
  <header class="fixed-top" id="sticky-header">
    <h3>吸顶悬浮导航栏 (80px)</h3>
  </header>
  <div class="spacer-top"></div>

  <!-- 用例 1 & 5: 受到吸顶栏可能遮挡的表单输入框 -->
  <div id="sticky-test-box" style="margin: 20px; padding: 10px; border: 1px solid #aaa;">
    <h4>吸顶遮挡避障测试区</h4>
    <label for="input-field-7">输入项 7：</label>
    <input id="input-field-7" type="text" placeholder="请输入文本">
  </div>

  <!-- 用例 6: 自定义控件与点击代理 (label + is-active) -->
  <div id="custom-option-box" style="margin: 20px; padding: 10px; border: 1px solid #aaa;">
    <h4>自定义单选组</h4>
    <ul class="custom-options">
      <li class="option-item" id="opt-A" onclick="selectOpt(this)">
        <label class="option-badge" onclick="event.stopPropagation(); selectOpt(this.parentElement);">A</label>
        <div>选项 A</div>
      </li>
      <li class="option-item" id="opt-D" onclick="selectOpt(this)">
        <label class="option-badge" onclick="event.stopPropagation(); selectOpt(this.parentElement);">D</label>
        <div>选项 D</div>
      </li>
    </ul>
  </div>

  <!-- 用例 3: CSS Scroll-Snap 页面 -->
  <div class="snap-container" id="snap-box">
    <div class="snap-section" style="background: #fafafa;">
      <h5>Section 1: 导读</h5>
    </div>
    <div class="snap-section" style="background: #f0f5ff;" id="snap-sec-2">
      <h5>Section 2: 目标区域</h5>
      <input type="checkbox" id="snap-checkbox"> <label for="snap-checkbox">Snap目标勾选</label>
    </div>
  </div>

  <!-- 用例 4: 嵌套独立滚动容器 -->
  <div class="nested-outer">
    <h4>嵌套容器测试</h4>
    <div class="nested-inner" id="nested-scroll-div">
      <div style="height: 250px; background: #fdfdfd;">
        <p>上层长文本说明...</p>
      </div>
      <input type="checkbox" id="agree-checkbox">
      <label for="agree-checkbox">同意许可协议</label>
    </div>
  </div>

  <!-- 用例 7: 富文本 iframe 协议化聚焦与追加 -->
  <div style="margin: 20px;">
    <h4>富文本编辑器</h4>
    <iframe id="ueditor_0" style="width: 100%; height: 160px; border: 1px solid #ccc;"></iframe>
  </div>

  <!-- 用例 2: 超长页面提交按钮 -->
  <div class="deep-spacer"></div>
  <div style="padding: 30px; text-align: center;">
    <button id="deep-submit" onclick="this.setAttribute('data-submitted', 'true');" style="padding: 10px 20px;">提交表单</button>
  </div>

  <script>
    function selectOpt(li) {
      document.querySelectorAll('#custom-option-box li.option-item').forEach(el => el.classList.remove('is-active'));
      li.classList.add('is-active');
    }

    // 初始化富文本 iframe 内容
    const ifr = document.getElementById('ueditor_0');
    ifr.contentDocument.open();
    ifr.contentDocument.write('<!doctype html><html><body contenteditable="true"><p>已有草稿：</p></body></html>');
    ifr.contentDocument.close();
  </script>
</body>
</html>"#;

        let file = std::env::temp_dir().join("stage-b-acceptance-fixture.html");
        std::fs::write(&file, html).unwrap();
        let url = format!("file:///{}", file.display().to_string().replace('\\', "/"));

        let mut session = launch_with(
            &binary,
            LaunchOptions {
                allow_unsafe_schemes: true,
                ..Default::default()
            },
            80,
        )
        .await
        .expect("launch real browser for acceptance suite");

        session.navigate(&url).await.unwrap();

        // -------------------------------------------------------------
        // 用例 5: Sticky 悬浮顶栏遮挡与智能避障 (Sticky Header Occlusion & Remediation)
        // -------------------------------------------------------------
        // 目标输入框在顶栏下方，调用 type_text 会自动通过 Layer 3 吸顶避障补偿并写入
        let res_type = session
            .type_text("#input-field-7", "避障成功文本")
            .await
            .unwrap();
        assert!(
            res_type.contains("[verified"),
            "用例 5 失败: 输入未验证成功: {res_type}"
        );
        let state_inp = session.read_state("#input-field-7").await.unwrap();
        assert_eq!(state_inp.value.as_deref(), Some("避障成功文本"));

        // -------------------------------------------------------------
        // 用例 6: 自定义控件与点击代理类名裁决 (Custom Class & Proxy E2E)
        // -------------------------------------------------------------
        let res_custom = session.click("#opt-D").await.unwrap();
        assert!(
            res_custom.contains("[effect=changed]"),
            "用例 6 失败: 自定义单选未返回 changed: {res_custom}"
        );
        let state_opt_d = session.read_state("#opt-D").await.unwrap();
        assert_eq!(
            state_opt_d.checked,
            Some(true),
            "用例 6 失败: is-active 未映射为 checked=true"
        );

        // -------------------------------------------------------------
        // 用例 3: CSS Scroll-Snap 页面沉降 (Scroll-Snap Containers)
        // -------------------------------------------------------------
        let res_snap = session.click("#snap-checkbox").await.unwrap();
        assert!(
            res_snap.contains("[effect=changed]"),
            "用例 3 失败: Snap 目标点击未生效: {res_snap}"
        );
        let state_snap = session.read_state("#snap-checkbox").await.unwrap();
        assert_eq!(state_snap.checked, Some(true));

        // -------------------------------------------------------------
        // 用例 4: 多层嵌套独立滚动容器 (Nested Scroll Containers)
        // -------------------------------------------------------------
        let res_nested = session.click("#agree-checkbox").await.unwrap();
        assert!(
            res_nested.contains("[effect=changed]"),
            "用例 4 失败: 嵌套容器复选框点击未生效: {res_nested}"
        );
        let state_nested = session.read_state("#agree-checkbox").await.unwrap();
        assert_eq!(state_nested.checked, Some(true));

        // -------------------------------------------------------------
        // 用例 7: 富文本 iframe 协议化聚焦与测不覆盖追加 (RichText focus_end_of_frame)
        // -------------------------------------------------------------
        let res_rich = session
            .type_text("#ueditor_0", "影视艺术空间构成追加段落 KEYWORD-空间构成")
            .await
            .unwrap();
        assert!(
            res_rich.contains("[verified"),
            "用例 7 失败: 富文本写入未验证: {res_rich}"
        );
        let state_rich = session.read_state("#ueditor_0").await.unwrap();
        let held_rich = state_rich.text.unwrap_or_default();
        assert!(
            held_rich.contains("已有草稿："),
            "用例 7 失败: 原有草稿被冲掉: {held_rich}"
        );
        assert!(
            held_rich.contains("KEYWORD-空间构成"),
            "用例 7 失败: 关键采分词未在场: {held_rich}"
        );

        // -------------------------------------------------------------
        // 用例 2: 超长页面深层控件滚动 (Deep Page Scroll: 15,000px)
        // -------------------------------------------------------------
        let res_deep = session.click("#deep-submit").await.unwrap();
        assert!(
            res_deep.contains("[effect="),
            "用例 2 失败: 深层按钮点击未响应: {res_deep}"
        );

        // -------------------------------------------------------------
        // 用例 1: 作业重跑零手动滚动断言 (Zero Manual Scroll E2E Benchmark)
        // -------------------------------------------------------------
        // 整个流程中未调用任何 session.scroll(dx, dy)，所有 6 个深层、遮挡、嵌套、Snap、iframe
        // 控件均通过动作内部自动 scrollIntoView 与四层验可见完成！
    }

    /// 验收用例：基于真实复现夹具 `ue.html` 的跨 iframe 富文本聚焦与分段追加写入
    /// 包含：
    /// 1. 跨 iframe 聚焦与光标折叠 (`focus_end_of_frame`)
    /// 2. 分段追加写入不覆盖 (`type` 动作保持前序已有内容)
    /// 3. 非输入/非富文本元素禁止静默降级为 textContent，直接抛错 FAILED
    #[tokio::test]
    #[ignore = "launches a real browser"]
    async fn test_ue_fixture_iframe_focus_and_append() {
        let _slot = temp_slot().await;
        let binary = find_browser().expect("set CUA_HUB_BROWSER to a Chrome/Edge executable");

        let fixture_file = std::env::temp_dir().join("ue-repro-fixture.html");
        let fallback_html = r#"<!doctype html>
<html><body>
<div id="plain-div">plain container</div>
<iframe id="ed" style="width:600px;height:200px"
  srcdoc="<body contenteditable='true' class='view' style='min-height:150px;border:1px solid #999;padding:8px'><p>hello</p></body>"></iframe>
</body></html>"#;
        std::fs::write(&fixture_file, fallback_html).unwrap();

        let url = format!(
            "file:///{}",
            fixture_file.display().to_string().replace('\\', "/")
        );

        let mut session = launch_with(
            &binary,
            LaunchOptions {
                allow_unsafe_schemes: true,
                ..Default::default()
            },
            80,
        )
        .await
        .expect("launch browser for ue fixture test");

        session.navigate(&url).await.unwrap();

        // 1. 验证对非输入元素的 type 绝不静默降级覆写 textContent，必须返回 FAILED 错误
        let non_editable_err = session
            .type_text("body", "非法尝试修改body")
            .await
            .expect_err("typing into non-editable body must fail");
        assert!(
            non_editable_err
                .to_string()
                .contains("neither an input/textarea nor contenteditable"),
            "non-editable error must clearly refuse silent overwrite: {non_editable_err}"
        );

        // 2. 验证第一次 type 追加写入 (针对 iframe 节点 #ed)
        let res1 = session.type_text("#ed", " - 第一次追加文本").await.unwrap();
        assert!(res1.contains("[verified"), "第一段写入应当通过验证: {res1}");
        let state1 = session.read_state("#ed").await.unwrap();
        let text1 = state1.text.unwrap_or_default();
        assert!(text1.contains("hello"), "原有内容 hello 必须保留: {text1}");
        assert!(
            text1.contains("第一次追加文本"),
            "新内容必须追加成功: {text1}"
        );

        // 3. 验证第二次分段 type 追加写入 (测不覆盖)
        let res2 = session.type_text("#ed", " - 第二次追加文本").await.unwrap();
        assert!(res2.contains("[verified"), "第二段写入应当通过验证: {res2}");
        let state2 = session.read_state("#ed").await.unwrap();
        let text2 = state2.text.unwrap_or_default();
        assert!(text2.contains("hello"), "初始 hello 仍必须保留: {text2}");
        assert!(
            text2.contains("第一次追加文本"),
            "第一段内容仍必须保留: {text2}"
        );
        assert!(
            text2.contains("第二次追加文本"),
            "第二段内容必须追加成功: {text2}"
        );
    }

    #[test]
    fn attached_and_persistent_sessions_never_delete_profile_dir() {
        assert!(!should_teardown_profile(
            false,
            true,
            Some(Path::new("/tmp/p"))
        ));
        assert!(!should_teardown_profile(false, false, None));
        assert!(!should_teardown_profile(
            true,
            false,
            Some(Path::new("/tmp/persist"))
        ));
        assert!(!should_teardown_profile(true, true, None));
        assert!(!should_teardown_profile(true, true, Some(Path::new(""))));
        assert!(should_teardown_profile(
            true,
            true,
            Some(Path::new("/tmp/ephemeral"))
        ));
    }

    #[test]
    fn persistent_profile_lock_is_detected_and_reported() {
        let dir = std::env::temp_dir().join(format!("cua-persist-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        ensure_persistent_profile_unlocked(&dir).expect("unlocked fresh persistent dir");
        std::fs::write(dir.join("SingletonLock"), b"1234").unwrap();
        std::fs::write(
            dir.join("DevToolsActivePort"),
            "9222\n/devtools/browser/abc\n",
        )
        .unwrap();
        let err = ensure_persistent_profile_unlocked(&dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--cdp-url"), "got: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_cdp_message_attaches_session_id_only_to_page_commands() {
        let page_msg = build_cdp_message(
            1,
            "Page.navigate",
            json!({"url": "https://a.com"}),
            Some("S123"),
        );
        assert_eq!(page_msg["sessionId"], "S123");

        let target_msg = build_cdp_message(2, "Target.getTargets", json!({}), Some("S123"));
        assert!(target_msg.get("sessionId").is_none());

        let browser_msg = build_cdp_message(3, "Browser.close", json!({}), Some("S123"));
        assert!(browser_msg.get("sessionId").is_none());
    }

    #[test]
    fn selector_cache_only_persists_unique_non_canvas_same_origin_hits() {
        let dir = std::env::temp_dir().join(format!("cua-cdp-selcache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = cua_core::state::StateDb::open(&dir.join("state.db")).unwrap();

        assert!(maybe_cache_selector_in_db(
            &db,
            "https://example.com/form",
            "button.submit",
            "#submit-btn",
            "button",
            false,
            1
        ));
        assert_eq!(
            db.element_cache_get("https://example.com/form", "button.submit")
                .unwrap()
                .as_deref(),
            Some("#submit-btn")
        );

        assert!(!maybe_cache_selector_in_db(
            &db,
            "https://example.com/form",
            "canvas.chart",
            "canvas.chart",
            "canvas",
            false,
            1
        ));
        assert!(!maybe_cache_selector_in_db(
            &db,
            "https://example.com/form",
            "iframe.ad",
            "iframe.ad",
            "iframe",
            true,
            1
        ));
        assert!(!maybe_cache_selector_in_db(
            &db,
            "https://example.com/form",
            ".item",
            ".item",
            "div",
            false,
            3
        ));
        assert!(db
            .element_cache_get("https://example.com/form", "canvas.chart")
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ax_ref_parsing_accepts_frame_backend_pairs() {
        assert_eq!(strip_ax_ref("f0-42"), Some("f0-42"));
        assert_eq!(strip_ax_ref("ref:f1-109"), Some("f1-109"));
        assert!(is_ax_ref("f0-1"));
        assert!(!is_ax_ref("#submit-btn"));
        assert!(!is_ax_ref("text=Submit-1"));
        assert!(!is_ax_ref("f-12"));
        assert!(!is_ax_ref("f0-abc"));
    }

    #[test]
    fn extract_js_builder_supports_tables_fields_links_and_rejects_missing_selectors() {
        let tbl = build_extract_js(&ExtractRequest {
            mode: "tables".into(),
            selectors: None,
            limit: 10,
        })
        .unwrap();
        assert!(tbl.contains("querySelectorAll('table')"));

        assert!(build_extract_js(&ExtractRequest {
            mode: "fields".into(),
            selectors: None,
            limit: 10,
        })
        .is_err());

        let mut map = std::collections::BTreeMap::new();
        map.insert("title".into(), "h1".into());
        let fld = build_extract_js(&ExtractRequest {
            mode: "fields".into(),
            selectors: Some(map),
            limit: 10,
        })
        .unwrap();
        assert!(fld.contains("\"title\""));
        assert!(fld.contains("\"h1\""));
    }

    /// Verify `page_location`, single-pass `ax_snapshot` (including `max_items=0` short-circuit),
    /// `click_ref` real readback, and `type_ref` real readback + non-editable refusal on a live page.
    ///
    /// Run with: `cargo test -p cua-engine-browser -- --ignored ref_readback_and_page_location_contracts`.
    #[tokio::test]
    #[ignore = "launches a real browser"]
    async fn ref_readback_and_page_location_contracts() {
        let _slot = temp_slot().await;
        let binary = find_browser().expect("set CUA_HUB_BROWSER to a Chrome/Edge executable");
        let html = "<!doctype html><meta charset=utf-8><title>cua ref readback fixture</title>\n\
             <input id=agree type=checkbox aria-label='Accept terms'>\n\
             <input id=field aria-label='Username'>\n\
             <input id=upper aria-label='Uppercase field'>\n\
             <div id=note contenteditable=true role=textbox aria-label='Rich note'>已有内容 KEEP-ME</div>\n\
             <button id=plainbtn>Save Draft</button>\n\
             <script>\n\
               const up = document.getElementById('upper');\n\
               up.addEventListener('input', () => { up.value = up.value.toUpperCase(); });\n\
               // Simulate React controlled-input instance value tracker override.\n\
               const fld = document.getElementById('field');\n\
               let shadowVal = '';\n\
               const nativeDesc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');\n\
               Object.defineProperty(fld, 'value', {\n\
                 get() { return nativeDesc.get.call(this); },\n\
                 set(v) { shadowVal = 'instance-bypass:' + v; nativeDesc.set.call(this, v); },\n\
                 configurable: true\n\
               });\n\
               fld.addEventListener('input', () => { fld.dataset.inputFired = 'yes'; });\n\
             </script>";
        let file = std::env::temp_dir().join("cua-ref-readback-fixture.html");
        std::fs::write(&file, html).unwrap();
        let url = format!("file:///{}", file.display().to_string().replace('\\', "/"));

        let mut session = launch_with(
            &binary,
            LaunchOptions {
                allow_unsafe_schemes: true,
                ..Default::default()
            },
            80,
        )
        .await
        .expect("launch a real browser");
        session.navigate(&url).await.unwrap();

        // 1. Lightweight page_location returns URL & title without AX tree.
        let (loc_url, loc_title) = session.page_location().await.unwrap();
        assert!(
            loc_url.contains("cua-ref-readback-fixture.html"),
            "{loc_url}"
        );
        assert_eq!(loc_title, "cua ref readback fixture");

        // 2. ax_snapshot(0, _) skips getFullAXTree cleanly; ax_snapshot(50, _) populates both in one pass.
        let (empty_cands, empty_text) = session.ax_snapshot(0, 8_000).await.unwrap();
        assert!(empty_cands.is_empty());
        assert!(empty_text.is_empty());

        let (cands, ax_text) = session.ax_snapshot(50, 8_000).await.unwrap();
        assert!(!cands.is_empty(), "expected AX candidates on fixture page");
        assert!(!ax_text.is_empty(), "expected formatted AX tree");

        let find_ref = |needle: &str| -> String {
            cands
                .iter()
                .find(|c| c.name.contains(needle))
                .unwrap_or_else(|| panic!("missing candidate `{needle}` in {cands:?}"))
                .ref_id
                .clone()
        };

        // 3. click_ref reports genuine [effect=changed] on checkbox toggle.
        let agree_ref = find_ref("Accept terms");
        let clicked = session.click_ref(&agree_ref).await.unwrap();
        assert!(clicked.contains("[effect=changed]"), "{clicked}");
        assert!(
            clicked.contains("checked Some(false)->Some(true)"),
            "{clicked}"
        );

        // 4. type_ref verifies input via native prototype setter & dispatches input event.
        let field_ref = find_ref("Username");
        let typed = session.type_ref(&field_ref, "alice-2026").await.unwrap();
        assert!(typed.contains("[verified: value reads as sent]"), "{typed}");
        let fired = session
            .eval("document.getElementById('field').dataset.inputFired")
            .await
            .unwrap();
        assert_eq!(fired.as_str(), Some("yes"));

        // 5. type_ref must NOT report fake [verified] when page rewrites value.
        let upper_ref = find_ref("Uppercase field");
        let err = session
            .type_ref(&upper_ref, "abc")
            .await
            .expect_err("uppercasing input must fail readback verification");
        assert!(err.to_string().starts_with("FAILED:"), "{err}");
        assert!(err.to_string().contains("ABC"), "{err}");

        // 6. type_ref on contenteditable appends via Input.insertText and verifies.
        let note_ref = find_ref("Rich note");
        let rich = session
            .type_ref(&note_ref, " REF-APPENDED-OK")
            .await
            .unwrap();
        assert!(rich.contains("[verified:"), "{rich}");
        let held = session
            .read_state("#note")
            .await
            .unwrap()
            .text
            .unwrap_or_default();
        assert!(held.contains("KEEP-ME"), "{held}");
        assert!(held.contains("REF-APPENDED-OK"), "{held}");

        // 7. type_ref on non-editable button must refuse without overwriting textContent.
        let btn_ref = find_ref("Save Draft");
        let refuse = session
            .type_ref(&btn_ref, "OVERWRITE")
            .await
            .expect_err("non-editable button must be rejected");
        assert!(refuse.to_string().contains("neither an input"), "{refuse}");
        let btn_text = session
            .eval("document.getElementById('plainbtn').textContent")
            .await
            .unwrap();
        assert_eq!(btn_text.as_str(), Some("Save Draft"));

        let _ = session.close().await;
    }

    #[tokio::test]
    #[ignore = "launches a real headless browser"]
    async fn state_changes_and_scoped_ax_snapshot_on_real_chrome() {
        let Some(binary) = find_browser() else {
            eprintln!("no Chrome/Edge installed; skipping");
            return;
        };
        let html = "<!doctype html><meta charset=utf-8><title>StateChanges Fixture</title>\
            <section aria-label='Order Panel' id='panel'>\
              <button id='alertbtn' onclick=\"alert('Order Confirmed!')\">Trigger Alert</button>\
              <button id='popupbtn' onclick=\"window.open('about:blank', '_blank')\">Open Popup</button>\
            </section>\
            <aside aria-label='Sidebar'>\
              <button id='sidebtn'>Sidebar Action</button>\
            </aside>";
        let file = std::env::temp_dir().join("cua-state-changes-fixture.html");
        std::fs::write(&file, html).unwrap();
        let url = format!("file:///{}", file.display().to_string().replace('\\', "/"));

        let mut session = launch_with(
            &binary,
            LaunchOptions {
                allow_unsafe_schemes: true,
                ..Default::default()
            },
            80,
        )
        .await
        .expect("launch a real browser");
        session.navigate(&url).await.unwrap();
        session.drain_events().await;
        let _ = session.take_state_changes();

        // 1. Query-scoped snapshot finds only the matching button without sidebar noise.
        let (q_cands, q_text) = session
            .ax_snapshot_scoped(50, 8_000, None, Some("trigger alert"))
            .await
            .unwrap();
        assert_eq!(q_cands.len(), 1, "got:\n{q_text}");
        assert!(q_text.contains("Trigger Alert"), "{q_text}");
        assert!(!q_text.contains("Sidebar Action"), "{q_text}");
        let alert_ref = q_cands[0].ref_id.clone();

        // 2. Subtree-scoped snapshot via `root_ref` (Order Panel section) omits Sidebar.
        let (all_cands, _) = session.ax_snapshot(50, 8_000).await.unwrap();
        let panel_ref = all_cands
            .iter()
            .find(|c| c.name == "Order Panel")
            .expect("Order Panel landmark")
            .ref_id
            .clone();
        let (_, panel_text) = session
            .ax_snapshot_scoped(50, 8_000, Some(&panel_ref), None)
            .await
            .unwrap();
        assert!(panel_text.contains("Trigger Alert"), "{panel_text}");
        assert!(panel_text.contains("Open Popup"), "{panel_text}");
        assert!(!panel_text.contains("Sidebar Action"), "{panel_text}");

        // 3. Clicking alert button must auto-dismiss without hanging and report DialogDismissed.
        let clicked = session.click_ref(&alert_ref).await.unwrap();
        assert!(!clicked.is_empty());
        session.drain_events().await;
        let changes = session.take_state_changes();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                BrowserStateChange::DialogDismissed { dialog_type, message, .. }
                if dialog_type == "alert" && message.contains("Order Confirmed!")
            )),
            "expected DialogDismissed in {changes:?}"
        );

        // 4. Clicking window.open button reports TabOpened in state_changes.
        let popup_ref = all_cands
            .iter()
            .find(|c| c.name == "Open Popup")
            .expect("Open Popup button")
            .ref_id
            .clone();
        let _ = session.click_ref(&popup_ref).await.unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        session.drain_events().await;
        let popup_changes = session.take_state_changes();
        assert!(
            popup_changes
                .iter()
                .any(|c| matches!(c, BrowserStateChange::TabOpened { .. })),
            "expected TabOpened in {popup_changes:?}"
        );

        let _ = session.close().await;
    }
}
