//! The consent prompt for live input: a system-modal Yes/No box, No by
//! default, on top of everything. It runs on its own thread so an unanswered
//! prompt (nobody at the desk, or no interactive desktop) counts as No after
//! the timeout instead of blocking the run.

use std::sync::mpsc::channel;
use std::time::Duration;

use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_SYSTEMMODAL, MB_TOPMOST, MB_YESNO, MessageBoxW,
};
use windows::core::{HSTRING, w};

/// True only when a person clicked Yes within `timeout_s` seconds.
pub fn ask(text: &str, timeout_s: u64) -> bool {
    let (tx, rx) = channel();
    let text = HSTRING::from(text);
    let spawned = std::thread::Builder::new().name("freefall-consent".into()).spawn(move || {
        // SAFETY: a modal message box owned by this thread.
        let answer = unsafe {
            MessageBoxW(
                None,
                &text,
                w!("Freefall: allow live input?"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND | MB_SYSTEMMODAL,
            )
        };
        let _ = tx.send(answer == IDYES);
    });
    if spawned.is_err() {
        return false;
    }
    // A prompt still open after the timeout is left to process exit.
    rx.recv_timeout(Duration::from_secs(timeout_s)).unwrap_or(false)
}
