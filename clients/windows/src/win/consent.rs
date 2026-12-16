//! The consent prompt for live input: a system-modal Yes/No box, No by
//! default, on top of everything. It runs on its own thread so an unanswered
//! prompt (nobody at the desk, or no interactive desktop) counts as No after
//! the timeout instead of blocking the run.
//!
//! Yes counts only when a person answered it: the low-level hooks (already
//! running) must have seen at least one key or button press that Windows did
//! not flag injected while the box was open, and no injected input from any
//! other program. A program that clicks Yes through UI Automation (no input
//! at all) or SendInput (injected) gets a No.

use std::sync::mpsc::channel;
use std::time::Duration;

use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_SYSTEMMODAL, MB_TOPMOST, MB_YESNO, MessageBoxW,
};
use windows::core::{HSTRING, w};

/// True only when a person clicked Yes within `timeout_s` seconds.
/// `counts` reads (physical presses, foreign injected events) from the hooks.
pub fn ask(text: &str, timeout_s: u64, counts: &dyn Fn() -> (u64, u64)) -> bool {
    let before = counts();
    let yes = prompt(text, timeout_s);
    let after = counts();
    crate::overlay::person_answered(yes, before, after)
}

fn prompt(text: &str, timeout_s: u64) -> bool {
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
