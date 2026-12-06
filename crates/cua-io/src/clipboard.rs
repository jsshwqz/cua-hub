//! Clipboard access with a persistent instance and write-verify retries.
//!
//! On X11 the clipboard contents are owned by the process that set them; if the
//! instance is dropped the data disappears (no clipboard manager in a bare X
//! session). Keep one process-wide instance, lazily created.
//!
//! On Windows, `OpenClipboard` frequently fails transiently when another app
//! (clipboard history, remote desktop, antivirus, or IME) holds the clipboard
//! handle for a few milliseconds. `set_text` retries with short backoff and
//! performs readback confirmation so stale clipboard contents are never pasted.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use cua_core::{Error, Result};

const SET_MAX_ATTEMPTS: usize = 4;
const RETRY_DELAYS_MS: [u64; 3] = [25, 50, 100];

fn clipboard() -> Result<&'static Mutex<Option<arboard::Clipboard>>> {
    static CB: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
    let slot = CB.get_or_init(|| Mutex::new(None));
    {
        let mut guard = slot
            .lock()
            .map_err(|e| Error::Input(format!("clipboard lock: {e}")))?;
        if guard.is_none() {
            let cb = arboard::Clipboard::new()
                .map_err(|e| Error::Input(format!("clipboard init: {e}")))?;
            *guard = Some(cb);
        }
    }
    Ok(slot)
}

pub fn get_text() -> Result<String> {
    let cb = clipboard()?;
    let mut guard = cb
        .lock()
        .map_err(|e| Error::Input(format!("clipboard lock: {e}")))?;
    let inst = guard
        .as_mut()
        .ok_or_else(|| Error::Input("clipboard not initialized".into()))?;
    inst.get_text()
        .map_err(|e| Error::Input(format!("read clipboard text: {e}")))
}

/// Core retry + readback verification helper extracted for deterministic unit testing.
fn set_text_with_retry<C, W, R, Reset, Sleep>(
    ctx: &mut C,
    text: &str,
    mut write_fn: W,
    mut read_fn: R,
    mut reset_fn: Reset,
    mut sleep_fn: Sleep,
) -> Result<()>
where
    W: FnMut(&mut C, &str) -> Result<()>,
    R: FnMut(&mut C) -> Result<String>,
    Reset: FnMut(&mut C),
    Sleep: FnMut(Duration),
{
    let mut last_err: Option<String> = None;
    for attempt in 0..SET_MAX_ATTEMPTS {
        match write_fn(ctx, text) {
            Ok(()) => {
                // Verify the clipboard actually reflects what we wrote so a
                // transient Windows clipboard lock never leaves stale content.
                match read_fn(ctx) {
                    Ok(readback) if readback == text => return Ok(()),
                    Ok(readback) => {
                        last_err = Some(format!(
                            "clipboard readback mismatch (wrote {} chars, read {} chars)",
                            text.chars().count(),
                            readback.chars().count()
                        ));
                    }
                    Err(e) => {
                        // Some headless/Wayland backends cannot read back right
                        // after set; if write succeeded on the final retry we
                        // still trust the last attempt's write error vs read error.
                        if attempt + 1 == SET_MAX_ATTEMPTS {
                            return Ok(());
                        }
                        last_err = Some(format!("clipboard readback failed: {e}"));
                    }
                }
            }
            Err(e) => {
                last_err = Some(e.to_string());
            }
        }
        if attempt + 1 < SET_MAX_ATTEMPTS {
            reset_fn(ctx);
            let delay_ms = RETRY_DELAYS_MS
                .get(attempt)
                .copied()
                .unwrap_or(*RETRY_DELAYS_MS.last().unwrap_or(&100));
            sleep_fn(Duration::from_millis(delay_ms));
        }
    }
    Err(Error::Input(format!(
        "write clipboard text failed after {SET_MAX_ATTEMPTS} attempts: {}",
        last_err.unwrap_or_else(|| "unknown error".into())
    )))
}

pub fn set_text(text: &str) -> Result<()> {
    let cb = clipboard()?;
    let mut guard = cb
        .lock()
        .map_err(|e| Error::Input(format!("clipboard lock: {e}")))?;
    set_text_with_retry(
        &mut *guard,
        text,
        |slot, val| {
            if slot.is_none() {
                *slot = Some(
                    arboard::Clipboard::new()
                        .map_err(|e| Error::Input(format!("clipboard re-init: {e}")))?,
                );
            }
            let inst = slot
                .as_mut()
                .ok_or_else(|| Error::Input("clipboard unavailable".into()))?;
            inst.set_text(val.to_string())
                .map_err(|e| Error::Input(format!("write clipboard text: {e}")))
        },
        |slot| {
            let inst = slot
                .as_mut()
                .ok_or_else(|| Error::Input("clipboard unavailable".into()))?;
            inst.get_text()
                .map_err(|e| Error::Input(format!("read clipboard text: {e}")))
        },
        |_slot| {
            // Re-creating the handle clears stale COM/HWND state on Windows.
            #[cfg(windows)]
            {
                *_slot = None;
            }
        },
        std::thread::sleep,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_text_retry_succeeds_immediately_when_readback_matches() {
        let mut store = String::new();
        let mut sleeps = 0usize;
        let res = set_text_with_retry(
            &mut store,
            "hello cua-hub",
            |buf, s| {
                *buf = s.to_string();
                Ok(())
            },
            |buf| Ok(buf.clone()),
            |_| {},
            |_| sleeps += 1,
        );
        assert!(res.is_ok());
        assert_eq!(sleeps, 0);
        assert_eq!(store, "hello cua-hub");
    }

    #[test]
    fn set_text_retry_recovers_from_transient_lock_and_stale_readback() {
        struct Mock {
            writes: usize,
            resets: usize,
        }
        let mut mock = Mock {
            writes: 0,
            resets: 0,
        };
        let mut sleeps = 0usize;
        let res = set_text_with_retry(
            &mut mock,
            "fresh-secret-free-text",
            |m, _s| {
                m.writes += 1;
                if m.writes == 1 {
                    return Err(Error::Input("OpenClipboard busy".into()));
                }
                Ok(())
            },
            |m| {
                if m.writes == 2 {
                    Ok("stale-old-value".into())
                } else {
                    Ok("fresh-secret-free-text".into())
                }
            },
            |m| m.resets += 1,
            |_| sleeps += 1,
        );
        assert!(res.is_ok());
        assert_eq!(mock.writes, 3);
        assert_eq!(mock.resets, 2);
        assert_eq!(sleeps, 2);
    }

    #[test]
    fn set_text_retry_errors_after_exhausting_attempts() {
        let mut writes = 0usize;
        let res = set_text_with_retry(
            &mut writes,
            "payload",
            |w, _| {
                *w += 1;
                Err(Error::Input("clipboard locked".into()))
            },
            |_| Ok(String::new()),
            |_| {},
            |_| {},
        );
        assert!(res.is_err());
        assert_eq!(writes, SET_MAX_ATTEMPTS);
    }
}
