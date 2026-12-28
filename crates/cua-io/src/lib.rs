//! Screen capture and input injection for cua-hub.

pub mod ambient_hud;
pub mod annotate_overlay;
pub mod apps;
pub mod capture;
pub mod clipboard;
pub mod control;
pub mod cursor_overlay;
pub mod exec;
pub mod hold;
pub mod input;
pub mod overlay;
pub mod recorder;
pub mod supervise;
pub mod takeover;
#[cfg(windows)]
pub mod wgc;

pub use apps::{launch_app, list_apps, AppInfo, AppSource, AppWindow, LaunchOutcome};
pub use capture::{
    capture_primary, capture_window, crop_region_jpeg, dpi_scale, encode_png, fit_to,
    foreground_window, image_hash, list_windows, make_dpi_aware, observe, observe_fast,
    observe_with_hash, primary_display_metrics, related_windows, screen_hash, CaptureSource,
    Captured, DisplayMetrics, Frame, WindowCapture, WindowInfo,
};
pub use clipboard::{get_text as clipboard_get, set_text as clipboard_set};
pub use exec::{run_command, CommandOutput};
pub use input::{
    apply, ascii_input_was_ime_corrupted, cursor_position, key_state, mouse_button,
    text_needs_ime_bypass,
};
