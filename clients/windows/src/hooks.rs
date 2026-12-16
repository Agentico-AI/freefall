//! Low-level keyboard and mouse hook data to the core's user events, pure.
//! The real monitor (`win::monitor`) installs WH_KEYBOARD_LL and WH_MOUSE_LL
//! on a thread of its own, never swallows an event (always CallNextHookEx),
//! and feeds these to the session: Esc twice stops everything, other user
//! input while the agent works takes over.
//!
//! The agent's own SendInput records each carry a one-time random tag in
//! dwExtraInfo. An event is the agent's only when Windows flags it injected
//! (LLKHF_INJECTED, LLMHF_INJECTED) and its tag is one the agent issued and
//! has not seen yet ([`is_ours`]). Anything else counts as the user's,
//! including another program's injected input carrying a copied tag: the
//! safe side. Background mode posts window messages that never pass through
//! these hooks.

use freefall_client_core::safety::{TagBook, UserEvent, UserEventKind};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_XBUTTONDOWN: u32 = 0x020B;
pub const WM_XBUTTONUP: u32 = 0x020C;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;
pub const VK_ESCAPE: u32 = 0x1B;
/// KBDLLHOOKSTRUCT.flags: the event was injected (SendInput, keybd_event).
pub const LLKHF_INJECTED: u32 = 0x10;
/// MSLLHOOKSTRUCT.flags: injected, and injected from a lower integrity level.
pub const LLMHF_INJECTED: u32 = 0x01;
pub const LLMHF_LOWER_IL_INJECTED: u32 = 0x02;

/// Was this keyboard (`keyboard: true`) or mouse event the agent's own? Uses
/// the tag up, so a copy of it later is the user's.
pub fn is_ours(book: &TagBook, keyboard: bool, flags: u32, extra: usize) -> bool {
    let injected = if keyboard {
        flags & LLKHF_INJECTED != 0
    } else {
        flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0
    };
    book.claim(extra as u64, injected)
}

/// What a GetMessageW return value means for a message loop: a message to
/// dispatch (non-zero), WM_QUIT (0), or an error (-1). Treating -1 as a
/// message, as `BOOL::as_bool` does, spins the loop forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pumped {
    Message,
    Quit,
    Failed,
}

pub fn pumped(get_message: i32) -> Pumped {
    match get_message {
        0 => Pumped::Quit,
        -1 => Pumped::Failed,
        _ => Pumped::Message,
    }
}

/// When the hook thread dies, Esc twice can no longer be seen: the session
/// stops as if the user pressed it (fail-safe), and the run ends.
pub fn hooks_lost(t: f64) -> [UserEvent; 2] {
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        ours: false,
        t,
    };
    [esc(t), esc(t + 0.01)]
}

/// KBDLLHOOKSTRUCT fields to an event. `ours` comes from [`is_ours`].
pub fn keyboard(wparam: u32, vk: u32, ours: bool, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_KEYDOWN | WM_SYSKEYDOWN => UserEventKind::KeyDown {
            escape: vk == VK_ESCAPE,
        },
        WM_KEYUP | WM_SYSKEYUP => UserEventKind::KeyUp,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        ours,
        t,
    })
}

/// MSLLHOOKSTRUCT fields to an event. `ours` comes from [`is_ours`].
pub fn mouse(wparam: u32, ours: bool, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_MOUSEMOVE => UserEventKind::MouseMove,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => UserEventKind::MouseDown,
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => UserEventKind::MouseUp,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => UserEventKind::Scroll,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        ours,
        t,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::safety::{Decision, InputArbiter};

    #[test]
    fn user_escape_twice_kills_and_agent_input_is_ignored() {
        let mut a = InputArbiter::new();
        let esc = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, false, t).unwrap();
        assert_eq!(a.observe(esc(0.0), true), Decision::Interrupt);
        assert_eq!(a.observe(esc(0.4), true), Decision::KillAll);
        // The agent's own Esc (tagged) never counts toward Esc twice.
        let mut a = InputArbiter::new();
        let ours = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, true, t).unwrap();
        assert_eq!(a.observe(ours(0.0), true), Decision::Ignore);
        assert_eq!(a.observe(ours(0.1), true), Decision::Ignore);
        assert!(!a.kill.stopped());
    }

    #[test]
    fn a_failed_message_loop_stops_instead_of_spinning() {
        assert_eq!(pumped(1), Pumped::Message);
        assert_eq!(pumped(0), Pumped::Quit);
        assert_eq!(pumped(-1), Pumped::Failed, "-1 is an error, not a message");
        let mut a = InputArbiter::new();
        let d: Vec<Decision> = hooks_lost(5.0).into_iter().map(|e| a.observe(e, false)).collect();
        assert_eq!(d.last(), Some(&Decision::KillAll), "losing the hooks stops the session");
    }

    #[test]
    fn user_clicks_take_over_and_unknown_messages_are_skipped() {
        let mut a = InputArbiter::new();
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, false, 1.0).unwrap(), true),
            Decision::Interrupt
        );
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, true, 1.1).unwrap(), true),
            Decision::Ignore
        );
        assert_eq!(
            keyboard(WM_SYSKEYDOWN, 0x12, false, 0.0).unwrap().kind,
            UserEventKind::KeyDown { escape: false }
        );
        assert_eq!(mouse(WM_MOUSEHWHEEL, false, 0.0).unwrap().kind, UserEventKind::Scroll);
        assert!(mouse(0x0999, false, 0.0).is_none());
        assert!(keyboard(0x0999, VK_ESCAPE, false, 0.0).is_none());
    }

    #[test]
    fn only_injected_events_with_an_unused_issued_tag_are_ours() {
        let book = TagBook::new();
        let tag = book.issue().unwrap() as usize;
        assert!(!is_ours(&book, true, 0, tag), "a physical key with our tag is the user's");
        assert!(is_ours(&book, true, LLKHF_INJECTED, tag));
        assert!(!is_ours(&book, true, LLKHF_INJECTED, tag), "a replayed tag is the user's");
        assert!(!is_ours(&book, false, LLMHF_INJECTED, 0x05C7_D1FE), "the old fixed tag is the user's");
        let tag = book.issue().unwrap() as usize;
        assert!(!is_ours(&book, false, LLKHF_INJECTED, tag), "the keyboard bit means nothing on a mouse event");
        assert!(is_ours(&book, false, LLMHF_LOWER_IL_INJECTED, tag));
        // Another program copies a tag it saw onto its own injected Esc twice:
        // used up, so it counts and stops the session.
        let mut a = InputArbiter::new();
        let copied = book.issue().unwrap() as usize;
        assert!(is_ours(&book, true, LLKHF_INJECTED, copied));
        for t in [0.0, 0.2] {
            let ours = is_ours(&book, true, LLKHF_INJECTED, copied);
            let d = a.observe(keyboard(WM_KEYDOWN, VK_ESCAPE, ours, t).unwrap(), true);
            if t > 0.0 {
                assert_eq!(d, Decision::KillAll);
            }
        }
    }
}
