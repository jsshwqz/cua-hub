//! Browser automation over the Chrome DevTools Protocol.
//!
//! Launches a local Chrome/Edge with an isolated profile and remote debugging,
//! then drives it with a JSON action loop powered by any OpenAI-compatible
//! vision model. The profile is isolated in the strict sense: every launch
//! creates a fresh directory that no earlier run can have left behind, and
//! teardown removes it again. Browser actions are intentionally separate from
//! the desktop [`cua_core::Action`] space: DOM selectors and page evaluation do
//! not map cleanly onto mouse coordinates.

mod agent;
mod cdp;
pub mod system1;
mod telemetry;

pub use agent::{
    parse_browser_action, parse_browser_actions, run_task, BrowserAction, BrowserOutcome,
    BrowserReport, BrowserRunOptions, BrowserTokenUsage,
};
pub use cdp::{
    build_extract_js, is_ax_ref, launch, strip_ax_ref, BrowserSession, BrowserTransport,
    ExtractRequest, FormFieldResult, LaunchOptions, OccluderInfo, PointerMover,
    ScrollVisibilityResult, TabInfo,
};
pub use system1::System1Config;
pub use telemetry::{
    format_ax_candidates, format_ax_candidates_scoped, parse_devtools_active_port_contents,
    validate_browser_url, validate_browser_url_with_policy, AxCandidate, BrowserStateChange,
    BrowserUrlPolicy, ConsoleEntry, NetworkEntry, BLOCKER_AT_JS, VISIBLE_JS,
};
